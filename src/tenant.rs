//! The tenant that the current work runs as.

use std::fmt;
use std::str::FromStr;
use std::sync::Arc;

use laravel::context::Context;
use laravel::db::{self, Condition, IntoExpr};
use laravel::event::{self, Event};
use laravel::task;
use serde::de::{self, Deserialize, DeserializeOwned, Deserializer};
use serde::{Serialize, Serializer};
use serde_json::Value;

use crate::{Error, Tenancy};

tokio::task_local! {
    static SCOPE: Scope;
}

#[derive(Clone)]
pub(crate) enum Scope {
    /// The tenant, with its row when the code that entered the tenant had it.
    Tenant(TenantId, Option<Arc<Tenant>>),
    Central,
}

impl Scope {
    pub(crate) fn current() -> Option<Self> {
        SCOPE.try_with(Clone::clone).ok()
    }
}

/// A tenant of the application.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Tenant {
    /// The ID that [`run`](crate::run) takes. It also names the tenant's database.
    pub id: TenantId,
    /// What the application keeps about the tenant, such as its name or its plan.
    pub data: Value,
    /// The domains that serve the tenant, oldest first.
    pub domains: Vec<String>,
    /// Whether the tenant is [down](crate::tenants::down) for maintenance.
    pub down: bool,
}

impl Tenant {
    /// Returns the value that [`data`](Self::data) holds under `key`, or `None` when it holds no
    /// such value or the value isn't a `T`.
    #[must_use]
    pub fn get<T: DeserializeOwned>(&self, key: &str) -> Option<T> {
        T::deserialize(self.data.get(key)?).ok()
    }

    /// Returns the URL of `location` on the tenant's first domain, with the scheme and the port
    /// of `APP_URL`. `location` is a path, or a URL of the application, such as `route!` returns.
    /// Outside a request, the framework builds each URL from `APP_URL`, which no tenant serves.
    ///
    /// ```no_run
    /// # async fn example() -> laravel::Result<()> {
    /// let tenant = laravel_tenantry::tenant().await?;
    /// let invoices = tenant.url("/invoices");
    /// # Ok(())
    /// # }
    /// ```
    ///
    /// A domain without a dot is a subdomain of the host of `APP_URL`. It returns `None` when
    /// the tenant has no domain.
    #[must_use]
    pub fn url(&self, location: &str) -> Option<String> {
        let domain = self.domains.first()?;
        let app_url = &laravel::config().app.url;
        let (scheme, authority) = app_url.split_once("://").unwrap_or(("http", app_url));
        let authority = authority.split('/').next().unwrap_or_default();
        let (host, port) = match authority.rfind(':') {
            // A colon inside the brackets of an IPv6 address starts no port.
            Some(colon) if !authority[colon..].contains(']') => authority.split_at(colon),
            _ => (authority, ""),
        };
        let subdomain_of = if domain.contains('.') { "" } else { host };
        let dot = if subdomain_of.is_empty() { "" } else { "." };

        // The path of a URL starts at the first `/` after its host.
        let path = match location.split_once("://") {
            Some((_, rest)) => rest.find('/').map_or("", |start| &rest[start..]),
            None => location,
        };
        let slash = if path.is_empty() || path.starts_with('/') {
            ""
        } else {
            "/"
        };

        Some(format!(
            "{scheme}://{domain}{dot}{subdomain_of}{port}{slash}{path}"
        ))
    }
}

/// Work started to [run](crate::run) as the tenant with this ID. A listener runs as the tenant,
/// before the work. A listener that fails is reported, and the work still runs.
///
/// A `run` inside work that already runs as the same tenant dispatches no event. A tenant's
/// migrations run as the tenant, so a listener can run before the tenant's tables exist.
#[derive(Event)]
#[event(at_dispatch)]
pub struct TenantEntered {
    /// The ID of the tenant that the work runs as.
    pub id: TenantId,
}

/// Work that [ran](crate::run) as the tenant with this ID ended. A listener still runs as the
/// tenant. When the work panics or is dropped, such as a request that the client closes, the
/// listeners run in a task of their own.
#[derive(Event)]
#[event(at_dispatch)]
pub struct TenantLeft {
    /// The ID of the tenant that the work ran as.
    pub id: TenantId,
}

/// A tenant's ID: 1 to 63 letters, digits, `-`, or `_`. It is text that can name a database, so
/// `007` and `7` are two tenants.
///
/// Each function that takes a tenant's ID takes a `TenantId` or an integer. Text becomes a
/// `TenantId` with `parse`, which checks it once:
///
/// ```no_run
/// # use laravel::model::model;
/// # #[model]
/// # pub struct Note { pub id: i64 }
/// # async fn example() -> laravel::Result<()> {
/// use laravel_tenantry::TenantId;
///
/// let acme: TenantId = "acme".parse()?;
/// let notes = laravel_tenantry::run(acme, || Note::query().count()).await?;
/// let first = laravel_tenantry::run(1, || Note::query().count()).await?;
/// # Ok(())
/// # }
/// ```
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct TenantId(Arc<str>);

impl TenantId {
    const MAX_LENGTH: usize = 63;

    /// Returns `text` as a tenant's ID.
    ///
    /// # Errors
    ///
    /// Returns [`Error::InvalidId`] when `text` isn't 1 to 63 letters, digits, `-`, or `_`.
    pub fn new(text: &str) -> Result<Self, Error> {
        let names_a_database =
            |byte: u8| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_';
        if text.is_empty() || text.len() > Self::MAX_LENGTH || !text.bytes().all(names_a_database) {
            return Err(Error::InvalidId);
        }

        Ok(Self(text.into()))
    }

    /// Returns the ID as text.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The ID as a number, when it is how that number is written. `scope` then compares a
    /// numeric `tenant_id` column with a number.
    fn as_number(&self) -> Option<i64> {
        let number: i64 = self.0.parse().ok()?;
        (number.to_string() == *self.0).then_some(number)
    }
}

impl fmt::Display for TenantId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(formatter)
    }
}

impl AsRef<str> for TenantId {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl PartialEq<str> for TenantId {
    fn eq(&self, other: &str) -> bool {
        *self.0 == *other
    }
}

impl PartialEq<&str> for TenantId {
    fn eq(&self, other: &&str) -> bool {
        *self.0 == **other
    }
}

impl FromStr for TenantId {
    type Err = Error;

    fn from_str(text: &str) -> Result<Self, Error> {
        Self::new(text)
    }
}

impl TryFrom<&str> for TenantId {
    type Error = Error;

    fn try_from(text: &str) -> Result<Self, Error> {
        Self::new(text)
    }
}

impl TryFrom<String> for TenantId {
    type Error = Error;

    fn try_from(text: String) -> Result<Self, Error> {
        Self::new(&text)
    }
}

impl From<&Self> for TenantId {
    fn from(id: &Self) -> Self {
        id.clone()
    }
}

/// An integer is digits with at most a `-` in front, so each one is a tenant's ID.
macro_rules! from_integers {
    ($($integer:ty),*) => {$(
        impl From<$integer> for TenantId {
            fn from(number: $integer) -> Self {
                Self(number.to_string().into())
            }
        }
    )*};
}

from_integers!(
    i8, i16, i32, i64, i128, isize, u8, u16, u32, u64, u128, usize
);

impl Serialize for TenantId {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.0)
    }
}

impl<'de> Deserialize<'de> for TenantId {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        Self::new(&text).map_err(de::Error::custom)
    }
}

/// Runs `work` as the tenant with the ID `id`, on the connection to its database. `row` is the
/// tenant's row, when the caller has it. The caller registers the connection first.
pub(crate) async fn within<T, F, W>(id: TenantId, row: Option<Arc<Tenant>>, work: F) -> T
where
    F: FnOnce() -> W,
    W: IntoFuture<Output = T>,
{
    let connection = connection(&id);

    // Work that already runs as this tenant enters no tenant, so it dispatches no event. It
    // keeps the tenant's row, when the outer work has it.
    if let Some(Scope::Tenant(current, outer)) = Scope::current()
        && current == id
    {
        return enter(Scope::Tenant(id, row.or(outer)), connection, work).await;
    }
    let scope = Scope::Tenant(id.clone(), row);

    enter(scope, connection, || async move {
        let mut leaving = Leaving(Some(id.clone()));
        announce(TenantEntered { id }).await;
        let output = work().await;
        if let Some(id) = leaving.0.take() {
            announce(TenantLeft { id }).await;
        }
        output
    })
    .await
}

/// The name of the connection to the database of tenant `id`. Returns `None` when tenants have no
/// database of their own.
pub(crate) fn connection(id: &TenantId) -> Option<String> {
    central_connection().map(|_| format!("tenant_{id}"))
}

/// The name of the application's own connection, when tenants have a database of their own.
pub(crate) fn central_connection() -> Option<String> {
    let config = laravel::config();
    config.get::<Tenancy>()?.database.as_ref()?;

    Some(config.database.default.clone())
}

/// Dispatches [`TenantLeft`] for work that ends before its end: a panic, or a request that the
/// client closes. Nothing can await in a drop, so the listeners run in a task of their own.
struct Leaving(Option<TenantId>);

impl Drop for Leaving {
    #[expect(
        clippy::disallowed_methods,
        reason = "each task enters the tenant itself, through `enter`"
    )]
    fn drop(&mut self) {
        let in_the_application =
            Context::current().is_some() && tokio::runtime::Handle::try_current().is_ok();
        let (Some(id), Some(scope), true) = (self.0.take(), Scope::current(), in_the_application)
        else {
            return;
        };
        let connection = connection(&id);
        let left = move || enter(scope, connection, || announce(TenantLeft { id }));

        // A graceful shutdown waits for background work. It admits none after it starts, so the
        // listeners then run in a plain task.
        let waited_for = {
            let left = left.clone();
            task::background(async move {
                left().await;
                Ok(())
            })
        };
        if waited_for.is_err() {
            task::spawn(left());
        }
    }
}

/// Dispatches `event`. A listener that fails is reported, and the tenant's work goes on. Work
/// outside the application, such as a task from `tokio::spawn`, has no listeners.
async fn announce<E: Send + Sync + 'static>(event: E) {
    if Context::current().is_none() {
        return;
    }
    if let Err(error) = Box::pin(event::dispatch(event)).await {
        laravel::report(error);
    }
}

/// Runs `work` as no tenant, for work that spans tenants, such as a report across all of them.
///
/// Inside `work`, queries on [tenant tables](crate::TenantryServiceProvider::tenant_table) need no
/// tenant, [`scope`] doesn't filter, and the default connection is the application's own again.
///
/// Only work awaited inside `work` runs this way. A task spawned from `work` does not, so spawn
/// it with [`spawn`].
pub async fn central<T, F, W>(work: F) -> T
where
    F: FnOnce() -> W,
    W: IntoFuture<Output = T>,
{
    enter(Scope::Central, central_connection(), work).await
}

/// Runs `work` in `scope`, with `connection` as the default connection.
async fn enter<T, F, W>(scope: Scope, connection: Option<String>, work: F) -> T
where
    F: FnOnce() -> W,
    W: IntoFuture<Output = T>,
{
    let work = SCOPE.scope(scope, async move { work().await });

    // Each scope keeps a copy of the future that it wraps, so the stack of a caller would grow
    // with every nested `run`. The box keeps that growth on the heap.
    match connection {
        Some(connection) => Box::pin(db::using_connection(connection, work)).await,
        None => Box::pin(work).await,
    }
}

/// Spawns `work` as a task that runs as the same tenant, or in the same [`central`] work, as the
/// code that calls it. [`laravel::task::spawn`] alone keeps the database connection, but not the
/// tenant.
#[expect(
    clippy::disallowed_methods,
    reason = "this is the spawn that carries the tenant"
)]
pub fn spawn<F>(work: F) -> tokio::task::JoinHandle<F::Output>
where
    F: Future + Send + 'static,
    F::Output: Send + 'static,
{
    match Scope::current() {
        Some(scope) => laravel::task::spawn(SCOPE.scope(scope, work)),
        None => laravel::task::spawn(work),
    }
}

/// Returns `name` as a key of the current tenant, such as `tenant:acme:settings`, for a store
/// that the tenants share: the cache, a lock, or a rate limiter. The framework has no cache
/// prefix for each tenant, so each key needs this call.
///
/// ```no_run
/// # async fn example() -> laravel::Result<()> {
/// use laravel::cache;
/// use laravel_tenantry::key;
///
/// let settings: Option<String> = cache::get(&key("settings")).await?;
/// # Ok(())
/// # }
/// ```
///
/// Outside a tenant, it returns `name`. A tenant's key starts with `tenant:`, so keep that
/// prefix out of the names of the central application.
#[must_use]
pub fn key(name: impl AsRef<str>) -> String {
    match current() {
        Ok(id) => format!("tenant:{id}:{}", name.as_ref()),
        Err(_) => name.as_ref().to_owned(),
    }
}

/// Returns `path` in the directory of the current tenant, such as `tenants/acme/photos`, for a
/// disk that the tenants share. The framework has no disk root for each tenant, so each path
/// needs this call.
///
/// ```no_run
/// # async fn example(photo: laravel::http::UploadedFile) -> laravel::Result<()> {
/// let stored = photo.store(&laravel_tenantry::path("photos")).await?;
/// # Ok(())
/// # }
/// ```
///
/// Outside a tenant, it returns `path`. [`tenants::delete`](crate::tenants::delete) deletes the
/// tenant's directory from each disk.
#[must_use]
pub fn path(path: impl AsRef<str>) -> String {
    let path = path.as_ref();
    match current() {
        Ok(id) => format!("{}/{}", directory(&id), path.trim_start_matches('/')),
        Err(_) => path.to_owned(),
    }
}

/// The directory that holds the files of the tenant with the ID `id`, on each disk.
pub(crate) fn directory(id: &TenantId) -> String {
    format!("tenants/{id}")
}

/// Returns `name` as a broadcast channel of the current tenant, such as `tenants.acme.orders.5`.
/// One broadcast server carries the channels of every tenant, so each channel of a tenant needs
/// this call, or a `tenants.{tenant_id}.` prefix in the event's `broadcast` attribute.
///
/// ```no_run
/// # async fn example(export_id: i64) -> laravel::Result<()> {
/// use laravel::broadcast;
/// use laravel_tenantry::channel;
/// use serde_json::json;
///
/// broadcast::private(channel(format!("exports.{export_id}")))
///     .send("export.progress", json!({ "percent": 75 }))
///     .await?;
/// # Ok(())
/// # }
/// ```
///
/// Register the channel as `tenants.{tenant}.exports.{export}`, and check the tenant with [`is`]
/// in its callback. Outside a tenant, it returns `name`.
#[must_use]
pub fn channel(name: impl AsRef<str>) -> String {
    match current() {
        Ok(id) => format!("tenants.{id}.{}", name.as_ref()),
        Err(_) => name.as_ref().to_owned(),
    }
}

/// Returns whether the current work runs as the tenant with the ID `tenant`. Use it to check a
/// tenant ID that the client sent, such as the `{tenant}` of a broadcast channel.
///
/// ```no_run
/// # use laravel::routing::Params;
/// async fn exports(Params((tenant, _export)): Params<(String, i64)>) -> bool {
///     laravel_tenantry::is(&tenant)
/// }
/// ```
#[must_use]
#[expect(
    clippy::needless_pass_by_value,
    reason = "the public API takes a tenant ID by value, as `run` does"
)]
pub fn is(tenant: impl ToString) -> bool {
    current().is_ok_and(|id| id.as_str() == tenant.to_string())
}

/// Returns the ID of the tenant the current work [runs](crate::run) as.
///
/// ```no_run
/// # fn example() -> laravel::Result<()> {
/// let tenant: laravel_tenantry::TenantId = laravel_tenantry::id()?;
/// # Ok(())
/// # }
/// ```
///
/// # Errors
///
/// Returns an error when no tenant is active, or when the ID isn't a `T`.
pub fn id<T: FromStr>() -> laravel::Result<T> {
    let id = current()?;

    id.as_str()
        .parse()
        .map_err(|_| Error::MismatchedId { id }.into())
}

/// The tenant that the current work runs as.
pub(crate) fn current() -> Result<TenantId, Error> {
    match Scope::current() {
        Some(Scope::Tenant(id, _)) => Ok(id),
        _ => Err(Error::NoTenant),
    }
}

/// Returns the condition that `column` holds the ID of the current tenant.
///
/// Pass it to `filter`, or to a relationship's `filter` option:
///
/// ```no_run
/// # use laravel::model::model;
/// # #[model]
/// # pub struct Project { pub id: i64, pub tenant_id: i64 }
/// # async fn example() -> laravel::Result<()> {
/// let projects = Project::query()
///     .filter(laravel_tenantry::scope(Project::tenant_id))
///     .get()
///     .await?;
/// # Ok(())
/// # }
/// ```
///
/// In [`central`] work, the condition matches every row. Outside both, it matches no row.
pub fn scope(column: impl IntoExpr) -> Condition {
    match Scope::current() {
        Some(Scope::Tenant(id, _)) => match id.as_number() {
            Some(number) => column.into_expr().eq(number),
            None => column.into_expr().eq(id.to_string()),
        },
        Some(Scope::Central) => db::all(None::<Condition>),
        None => db::any(None::<Condition>),
    }
}
