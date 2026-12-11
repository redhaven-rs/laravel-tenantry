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

        (!label.is_empty() && !label.contains('.')).then(|| Self(label.to_owned()))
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
    use std::net::Ipv6Addr;

    use proptest::prelude::*;

    use super::{CentralDomains, Host, host_of};

    /// A label of a name, in either case.
    fn label() -> impl Strategy<Value = String> {
        "[a-zA-Z0-9_-]{1,63}"
    }

    /// A name, in either case.
    fn name() -> impl Strategy<Value = String> {
        prop::collection::vec(label(), 1..5)
            .prop_map(|labels| labels.join("."))
            .prop_filter("a name has 253 characters at most", |name| {
                name.len() <= 253
            })
    }

    /// Text that is close to a host: labels, dots, cases, and a few other characters.
    fn text() -> impl Strategy<Value = String> {
        "[a-zA-Z0-9._: /@\\[\\]é-]{0,40}"
    }

    /// The rules of a name, written out once more.
    fn names_a_host(host: &str) -> bool {
        let label = |label: &str| {
            (1..=63).contains(&label.chars().count())
                && label
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        };

        host.chars().count() <= 253 && host.split('.').all(label)
    }

    proptest! {
        #[test]
        fn a_request_host_is_in_lower_case_without_a_dot_at_its_end(
            host in text(),
            dots in "\\.{0,3}",
        ) {
            let of_request = Host::of_request(&format!("{host}{dots}"));

            prop_assert!(!of_request.as_str().bytes().any(|byte| byte.is_ascii_uppercase()));
            prop_assert!(!of_request.as_str().ends_with('.'));
            prop_assert_eq!(&Host::of_request(of_request.as_str()), &of_request);
            prop_assert_eq!(&Host::of_request(&host.to_ascii_uppercase()), &of_request);
        }

        #[test]
        fn a_written_domain_loses_one_dot_at_its_end(domain in text()) {
            let domain = domain.trim_end_matches('.');
            let written = Host::written(domain);

            prop_assert_eq!(&written, &Host::of_request(domain));
            prop_assert_eq!(&Host::written(&format!("{domain}.")), &written);
            let twice = Host::written(&format!("{domain}.."));
            prop_assert_eq!(twice.as_str(), format!("{}.", written.as_str()));
            prop_assert!(!twice.is_a_name());
        }

        #[test]
        fn a_name_is_labels_of_letters_digits_dashes_and_underscores(host in text()) {
            let host = Host::of_request(&host);

            prop_assert_eq!(host.is_a_name(), names_a_host(host.as_str()));
        }

        #[test]
        fn a_name_with_one_bad_label_is_refused(
            name in name(),
            bad in prop_oneof![
                Just(String::new()),
                "[a-z0-9]{64,80}",
                "[a-z0-9]{0,5}[ é/:@\\[\\]*][a-z0-9]{0,5}",
            ],
            at in any::<prop::sample::Index>(),
        ) {
            prop_assert!(Host::of_request(&name).is_a_name());
            let mut labels: Vec<&str> = name.split('.').collect();
            let at = at.index(labels.len() + 1);
            labels.insert(at, &bad);

            // A host from `of_request` or `written` loses an empty label at its end.
            prop_assert!(!Host(labels.join(".").to_ascii_lowercase()).is_a_name());
        }

        #[test]
        fn a_name_of_more_than_253_characters_is_refused(
            labels in prop::collection::vec("[a-z]{63}", 4..6),
        ) {
            prop_assert!(!Host::written(&labels.join(".")).is_a_name());
        }

        #[test]
        fn a_host_one_level_below_a_central_domain_gives_its_first_label(
            central in name(),
            before in "[a-zA-Z.]{0,8}",
        ) {
            let central = Host::of_request(&central);
            let host = Host::of_request(&format!("{before}{}", central.as_str()));
            let label = before
                .strip_suffix('.')
                .filter(|label| !label.is_empty() && !label.contains('.'))
                .map(Host::of_request);

            prop_assert_eq!(host.label_below(&central), label, "{}", host.as_str());
        }

        #[test]
        fn central_domains_keep_each_host_in_order_in_lower_case(
            entries in prop::collection::vec(
                (
                    prop_oneof![
                        (name(), "\\.?").prop_map(|(name, dot)| format!("{name}{dot}")),
                        any::<Ipv6Addr>().prop_map(|address| format!("[{address}]")),
                    ],
                    prop::option::of(1..=u16::MAX),
                    " {0,2}",
                ),
                1..5,
            ),
        ) {
            let domains = entries
                .iter()
                .map(|(host, port, space)| {
                    let port = port.map_or_default(|port| format!(":{port}"));
                    format!("{space}{host}{port}{space}")
                })
                .collect::<Vec<_>>()
                .join(",");
            let hosts: Vec<_> = entries
                .iter()
                .map(|(host, ..)| Host::of_request(host))
                .collect();

            let parsed = domains.parse::<CentralDomains>();
            prop_assert_eq!(parsed.map(|domains| domains.0), Ok(hosts), "{}", domains);
        }

        #[test]
        fn central_domains_refuse_a_list_without_a_host(domains in "[, \t]{0,10}") {
            prop_assert!(domains.parse::<CentralDomains>().is_err());
        }

        #[test]
        fn central_domains_refuse_a_list_with_a_bad_entry(
            names in prop::collection::vec(name(), 0..4),
            bad in prop_oneof![
                name().prop_map(|name| format!("{name}..")),
                name().prop_map(|name| format!("{name}:0")),
                name().prop_map(|name| format!("{name}:65536")),
                name().prop_map(|name| format!("{name}:+80")),
                name().prop_map(|name| format!("{name}:")),
                name().prop_map(|name| format!("{name}:80:80")),
                Just("[::1".to_owned()),
                Just("[not an address]".to_owned()),
                "[a-z]{1,5}[ /@*][a-z]{1,5}",
            ],
            at in any::<prop::sample::Index>(),
        ) {
            let mut entries = names;
            let at = at.index(entries.len() + 1);
            entries.insert(at, bad);
            let domains = entries.join(",");

            prop_assert!(domains.parse::<CentralDomains>().is_err(), "{}", domains);
        }

        #[test]
        fn a_url_gives_the_host_that_it_was_built_from(
            scheme in "[a-z][a-z0-9+.-]{0,6}",
            user in prop::option::of("[a-zA-Z0-9._~%!$&'()*+,;=:-]{0,12}"),
            host in prop_oneof![
                name(),
                any::<Ipv6Addr>().prop_map(|address| format!("[{address}]")),
            ],
            port in prop::option::of(any::<u16>()),
            rest in prop::option::of("[/?#][ -~]{0,20}"),
        ) {
            let user = user.map_or_default(|user| format!("{user}@"));
            let port = port.map_or_default(|port| format!(":{port}"));
            let url = format!("{scheme}://{user}{host}{port}{}", rest.unwrap_or_default());

            prop_assert_eq!(host_of(&url), Some(host.as_str()), "{}", url);
        }

        #[test]
        fn the_host_of_any_text_is_part_of_its_authority(
            scheme in "[a-z]{0,4}",
            rest in "[a-z:/@\\[\\]?#.é]{0,30}",
        ) {
            let url = format!("{scheme}://{rest}");
            if let Some(host) = host_of(&url) {
                prop_assert!(!host.is_empty());
                prop_assert!(url.contains(host));
                prop_assert!(!host.contains(['/', '?', '#', '@']));
                if host.starts_with('[') {
                    prop_assert!(host.ends_with(']'));
                } else {
                    prop_assert!(!host.contains(':'));
                }
            }
        }
    }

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

    #[test]
    fn a_host_with_an_empty_first_label_is_not_below_a_central_domain() {
        let central = Host::of_request("example.com");

        assert_eq!(Host::of_request(".example.com").label_below(&central), None);
        assert_eq!(
            Host::of_request("acme.example.com").label_below(&central),
            Some(Host::of_request("acme"))
        );
    }
}
