//! The hosts of requests, and the domains that serve tenants or the application itself.

pub(crate) use laravel_tenantry_host::{CentralDomains, Host, host_of};

use crate::Tenancy;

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
