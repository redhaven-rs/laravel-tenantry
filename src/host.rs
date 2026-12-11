//! The hosts of requests, and the domains that serve tenants or the application itself.

use std::net::Ipv6Addr;
use std::num::NonZeroU16;
use std::str::FromStr;

use crate::Tenancy;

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
    pub(crate) fn label_below(&self, central: &Self) -> Option<Self> {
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
pub(crate) fn host_of(url: &str) -> Option<&str> {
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
