//! Finds the tenant that a request is for, and runs the request as that tenant.

use std::any::Any;
use std::net::Ipv6Addr;
use std::num::NonZeroU16;
use std::pin::Pin;
use std::str::FromStr;

use laravel::http::middleware::Throttle;
use laravel::http::{Next, Request, Response, middleware};

use crate::registry::{self, Tenant};
use crate::tenant;
use crate::{Error, Tenancy, TenantId, central};

/// Finds the tenant that a request is for. [`by`] has a resolver for each usual way. Write one
/// for any other way, such as a claim of a token:
///
/// ```no_run
/// use laravel::http::Request;
/// use laravel_tenantry::{Resolver, Tenant, tenants};
///
/// struct ByApiKey;
///
/// impl Resolver for ByApiKey {
///     async fn resolve(&self, request: &Request) -> laravel::Result<Option<Tenant>> {
///         let Some(key) = request.header("x-api-key") else {
///             return Ok(None);
///         };
///         let Some((tenant, _secret)) = key.split_once('.') else {
///             return Ok(None);
///         };
///
///         tenants::find_or_fail(tenant.parse::<laravel_tenantry::TenantId>()?).await.map(Some)
///     }
/// }
/// ```
pub trait Resolver: Send + Sync + 'static {
    /// Returns the tenant that `request` is for, or `None` when `request` names no tenant.
    ///
    /// # Errors
    ///
    /// Return an error with the status 404, such as that of
    /// [`tenants::find_or_fail`](crate::tenants::find_or_fail), when `request` names a tenant
    /// that doesn't exist.
    fn resolve(
        &self,
        request: &Request,
    ) -> impl Future<Output = laravel::Result<Option<Tenant>>> + Send;
}

type Resolving<'a> = Pin<Box<dyn Future<Output = laravel::Result<Option<Tenant>>> + Send + 'a>>;

/// A [`Resolver`] that the configuration can hold.
pub(crate) trait Stored: Send + Sync {
    fn resolve<'a>(&'a self, request: &'a Request) -> Resolving<'a>;
}

impl<R: Resolver> Stored for R {
    fn resolve<'a>(&'a self, request: &'a Request) -> Resolving<'a> {
        Box::pin(Resolver::resolve(self, request))
    }
}

/// The resolvers that Tenantry has. Give one or more to
/// [`TenantryServiceProvider::identify`](crate::TenantryServiceProvider::identify).
///
/// A resolver that reads the host matches it with the `domains` table. The others read a tenant
/// ID. The client chooses a header, a query parameter, a cookie, and the `Origin` header, so the
/// application must check that its user belongs to the tenant.
pub mod by {
    use super::{By, Source};

    /// The host of the request, such as `acme.example.com`. A central domain names no tenant.
    #[must_use]
    pub fn domain() -> By {
        By(Source::Domain)
    }

    /// The first label of a host that is one level below a central domain, such as `acme` in
    /// `acme.example.com`. The `domains` table holds the label. Another host that isn't a central
    /// domain is not found.
    #[must_use]
    pub fn subdomain() -> By {
        By(Source::Subdomain)
    }

    /// [`subdomain`] for a host that is one level below a central domain, and [`domain`] for
    /// any other host.
    #[must_use]
    pub fn domain_or_subdomain() -> By {
        By(Source::DomainOrSubdomain)
    }

    /// The route parameter `tenant`, as in `/{tenant}/projects`.
    #[must_use]
    pub fn path() -> By {
        route("tenant")
    }

    /// The route parameter `name`, in the path or the domain of the route.
    #[must_use]
    pub fn route(name: impl Into<String>) -> By {
        By(Source::Route(name.into()))
    }

    /// The header `X-Tenant`, then the query parameter `tenant`, then the cookie `tenant`.
    #[must_use]
    pub fn request_data() -> By {
        By(Source::RequestData)
    }

    /// The header `name`.
    #[must_use]
    pub fn header(name: impl Into<String>) -> By {
        By(Source::Header(name.into()))
    }

    /// The query parameter `name`.
    #[must_use]
    pub fn query(name: impl Into<String>) -> By {
        By(Source::Query(name.into()))
    }

    /// The cookie `name`. Identification runs before the framework decrypts cookies, so keep
    /// this cookie out of encryption with `EncryptCookies::except`.
    #[must_use]
    pub fn cookie(name: impl Into<String>) -> By {
        By(Source::Cookie(name.into()))
    }

    /// The host of the `Origin` header, for an API that the tenants' sites call from a browser.
    /// A central domain names no tenant.
    #[must_use]
    pub fn origin() -> By {
        By(Source::Origin)
    }
}

/// A resolver from [`by`].
#[derive(Clone, Debug)]
pub struct By(Source);

#[derive(Clone, Debug)]
enum Source {
    Domain,
    Subdomain,
    DomainOrSubdomain,
    Origin,
    Route(String),
    Header(String),
    Query(String),
    Cookie(String),
    RequestData,
}

/// What a request gives to find its tenant.
enum Named {
    Id(String),
    Domain(Host),
}

impl By {
    /// Whether `resolver` is from [`by`] and reads the host of the request.
    pub(crate) fn reads_host(resolver: &dyn Any) -> bool {
        let source = resolver.downcast_ref::<Self>().map(|by| &by.0);

        matches!(
            source,
            Some(Source::Domain | Source::Subdomain | Source::DomainOrSubdomain)
        )
    }

    fn named(&self, request: &Request) -> Result<Option<Named>, Error> {
        let id = |id: Option<String>| Ok(id.map(Named::Id));

        match &self.0 {
            Source::Domain => of_host(&request.host(), false, true),
            Source::Subdomain => of_host(&request.host(), true, false),
            Source::DomainOrSubdomain => of_host(&request.host(), true, true),
            Source::Origin => match request.header("origin").and_then(host_of) {
                Some(host) => of_host(host, false, true),
                None => Ok(None),
            },
            Source::Route(name) => id(request.route(name).map(str::to_owned)),
            Source::Header(name) => id(header(request, name)),
            Source::Query(name) => id(query(request, name)),
            Source::Cookie(name) => id(request.cookie(name)),
            Source::RequestData => id(header(request, "x-tenant")
                .or_else(|| query(request, "tenant"))
                .or_else(|| request.cookie("tenant"))),
        }
    }
}

impl Resolver for By {
    async fn resolve(&self, request: &Request) -> laravel::Result<Option<Tenant>> {
        let tenant = match self.named(request)? {
            None => return Ok(None),
            Some(Named::Domain(domain)) => registry::for_host(&domain).await?,
            // Text that can't be a tenant ID names no tenant, so it needs no query.
            Some(Named::Id(id)) => match TenantId::new(&id) {
                Ok(id) => registry::find(id).await?,
                Err(_) => None,
            },
        };

        tenant.map(Some).ok_or_else(|| Error::Unidentified.into())
    }
}

/// What `host` gives: nothing when it is a central domain, its first label when it is one level
/// below a central domain and `subdomains` is set, and all of it when `domains` is set.
fn of_host(host: &str, subdomains: bool, domains: bool) -> Result<Option<Named>, Error> {
    let host = Host::of_request(host);
    let central = central_domains();
    if central.contains(&host) {
        return Ok(None);
    }

    // One central domain can be below another, so the host is tried against each of them.
    let label = central.iter().find_map(|central| host.label_below(central));
    match label {
        Some(label) if subdomains => Ok(Some(Named::Domain(label))),
        _ if domains => Ok(Some(Named::Domain(host))),
        _ => Err(Error::Unidentified),
    }
}

/// The domains that serve the application itself: `CENTRAL_DOMAINS`, or the host of `APP_URL`.
pub(crate) fn central_domains() -> Vec<Host> {
    let config = laravel::config();
    let tenancy = config.get::<Tenancy>();
    match tenancy.and_then(|tenancy| tenancy.central_domains.clone()) {
        Some(domains) => domains,
        None => host_of(&config.app.url)
            .map(Host::of_request)
            .into_iter()
            .collect(),
    }
}

/// A host as the `domains` table and the central domains hold it: in lower case, and without a
/// dot at its end. So `Acme.Example.com.` is `acme.example.com`. Two hosts compare only in this
/// form.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Host(String);

impl Host {
    /// The host of a request, or a domain to look up. A request's host can end in more than one
    /// dot, so each of them goes.
    pub(crate) fn of_request(host: &str) -> Self {
        Self(host.trim_end_matches('.').to_ascii_lowercase())
    }

    /// `domain` as its writer means it: without the one dot that can end a full name. A second
    /// dot stays, so [`is_a_name`](Self::is_a_name) refuses it.
    pub(crate) fn written(domain: &str) -> Self {
        let domain = domain.strip_suffix('.').unwrap_or(domain);

        Self(domain.to_ascii_lowercase())
    }

    /// Whether the host is a name: labels of 1 to 63 letters, digits, `-`, or `_`, with a `.`
    /// between them, and 253 characters at most.
    pub(crate) fn is_a_name(&self) -> bool {
        let in_a_label = |byte: u8| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_');
        let names_a_label =
            |label: &str| (1..=63).contains(&label.len()) && label.bytes().all(in_a_label);

        self.0.len() <= 253 && self.0.split('.').all(names_a_label)
    }

    pub(crate) fn as_str(&self) -> &str {
        &self.0
    }

    /// The first label of the host, when the host is one level below `central`. So `acme` of
    /// `acme.example.com` below `example.com`.
    fn label_below(&self, central: &Self) -> Option<Self> {
        let label = self.0.strip_suffix(&central.0)?.strip_suffix('.')?;

        (!label.contains('.')).then(|| Self(label.to_owned()))
    }
}

impl From<Host> for String {
    fn from(host: Host) -> Self {
        host.0
    }
}

/// The central domains that `CENTRAL_DOMAINS` names, with commas between them. An entry can have
/// a port, as the host of `APP_URL` can.
pub(crate) struct CentralDomains(pub(crate) Vec<Host>);

impl FromStr for CentralDomains {
    type Err = String;

    fn from_str(domains: &str) -> Result<Self, Self::Err> {
        let domain = |entry: &str| {
            // An IPv6 address has colons of its own, and brackets around it.
            let (host, port) = match entry.rsplit_once(':') {
                Some((host, port)) if !entry.ends_with(']') => (host, Some(port)),
                _ => (entry, None),
            };
            let host = Host::written(host);
            let address = host
                .as_str()
                .strip_prefix('[')
                .and_then(|host| host.strip_suffix(']'));
            let is_a_host = match address {
                Some(address) => address.parse::<Ipv6Addr>().is_ok(),
                None => host.is_a_name(),
            };
            let is_a_port = |port: &str| {
                port.bytes().all(|byte| byte.is_ascii_digit()) && port.parse::<NonZeroU16>().is_ok()
            };

            if is_a_host && port.is_none_or(is_a_port) {
                Ok(host)
            } else {
                Err(format!("`{entry}` isn't a host, or a host and a port"))
            }
        };
        let entries = domains.split(',').map(str::trim);
        let domains: Vec<_> = entries
            .filter(|entry| !entry.is_empty())
            .map(domain)
            .collect::<Result<_, _>>()?;

        if domains.is_empty() {
            Err("it names no host".to_owned())
        } else {
            Ok(Self(domains))
        }
    }
}

/// The host of `url`, without its port.
fn host_of(url: &str) -> Option<&str> {
    let authority = url.split_once("://")?.1.split(['/', '?', '#']).next()?;
    let host = authority
        .rsplit_once('@')
        .map_or(authority, |(_, host)| host);
    let end = match host.strip_prefix('[') {
        // An IPv6 address has colons of its own.
        Some(address) => address.find(']')? + 2,
        None => host.find(':').unwrap_or(host.len()),
    };

    (end > 0).then(|| &host[..end])
}

fn header(request: &Request, name: &str) -> Option<String> {
    request.header(name).map(str::to_owned)
}

fn query(request: &Request, name: &str) -> Option<String> {
    let mut pairs = form_urlencoded::parse(request.uri().query()?.as_bytes());

    pairs
        .find(|(key, _)| key == name)
        .map(|(_, value)| value.into_owned())
}

/// Runs the request as the tenant that the first resolver finds. A request for which no resolver
/// finds a tenant runs in [`central`]. A request for a tenant that is down gets a 503.
#[middleware]
pub(crate) async fn identify(request: Request, next: Next) -> laravel::Result<Response> {
    let config = laravel::config();
    let resolvers = config
        .get::<Tenancy>()
        .map(|tenancy| tenancy.resolvers.as_slice());

    for resolver in resolvers.unwrap_or_default() {
        if let Some(tenant) = resolver.resolve(&request).await? {
            if tenant.down {
                return Err(Error::Down.into());
            }
            return registry::run(tenant, || next.run(request)).await;
        }
    }

    Ok(central(|| next.run(request)).await)
}

/// The session key that holds the session's owner.
const OWNER: &str = "_tenant";

/// Keeps a session with the tenant that started it. A session that reaches another tenant, or
/// the central application, starts again empty, so its user is a guest there.
///
/// Sessions in a tenant's own database are already apart. This check is for a store that the
/// tenants share, such as Redis, a cookie, or a central `sessions` table.
#[middleware]
pub(crate) async fn keep_sessions_apart(request: Request, next: Next) -> laravel::Result<Response> {
    let Ok(session) = request.session().cloned() else {
        return Ok(next.run(request).await);
    };
    let owner = tenant::current().map_or_default(|id| id.to_string());

    // A session without the stamp can be another tenant's, or older than this check.
    if session.get::<String>(OWNER).as_deref() != Some(owner.as_str()) {
        session.invalidate()?;
        session.put(OWNER, owner.clone());
    }

    let response = next.run(request).await;
    // Work that invalidates or flushes the session takes the stamp away. The session is still
    // this owner's, so the next request keeps what the work put in it.
    session.put(OWNER, owner);
    Ok(response)
}

/// Stops a request that no tenant serves with a 404. Put it on the routes of the tenants.
#[middleware]
pub async fn require_tenant(request: Request, next: Next) -> laravel::Result<Response> {
    if tenant::current().is_err() {
        laravel::abort!(404);
    }

    Ok(next.run(request).await)
}

/// Counts the requests of a route with `throttle`, for each tenant apart. The framework's
/// `Throttle` counts a client by user ID or by IP address only, so two tenants that share a cache
/// store share one count for the user `1`.
///
/// ```no_run
/// # use laravel::routing::Router;
/// # async fn store() {}
/// # fn web(route: &mut Router) {
/// use laravel::http::middleware::Throttle;
///
/// route
///     .post("/uploads", store)
///     .middleware(laravel_tenantry::throttle("uploads", Throttle::per_minute(60)));
/// # }
/// ```
///
/// `bucket` names what the routes count, as `Throttle::bucket` does. It replaces a bucket of
/// `throttle`. A request that no tenant serves counts in the bucket without a tenant.
#[middleware]
pub async fn throttle(
    request: Request,
    next: Next,
    bucket: &'static str,
    throttle: Throttle,
) -> laravel::Result<Response> {
    let throttle = throttle.bucket(tenant::key(bucket));

    throttle.handle(request, next).await
}

/// Stops a request that a tenant serves with a 404. Put it on the routes of the central
/// application, such as its sign-up page.
#[middleware]
pub async fn require_central(request: Request, next: Next) -> laravel::Result<Response> {
    if tenant::current().is_ok() {
        laravel::abort!(404);
    }

    Ok(next.run(request).await)
}

#[cfg(test)]
mod tests {
    use super::host_of;

    #[test]
    fn a_url_gives_its_host_without_the_port() {
        assert_eq!(
            host_of("https://Acme.Example.com"),
            Some("Acme.Example.com")
        );
        assert_eq!(
            host_of("http://localhost:8000/login?next=/"),
            Some("localhost")
        );
        assert_eq!(
            host_of("https://user:secret@acme.test:8443"),
            Some("acme.test")
        );
        assert_eq!(host_of("http://[::1]:8000/"), Some("[::1]"));
        assert_eq!(host_of("null"), None);
        assert_eq!(host_of("https://"), None);
    }
}
