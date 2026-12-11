mod common;

use common::tenant_id;

use laravel::cookie::EncryptCookies;
use laravel::http::Request;
use laravel::http::middleware::Throttle;
use laravel::prelude::*;
use laravel::session::StartSession;
use laravel::testing::prelude::*;
use laravel_tenantry::{
    Resolver, Tenant, TenantId, TenantryServiceProvider, by, id, require_central, require_tenant,
    tenant, tenants, throttle,
};
use serde_json::json;

async fn whoami() -> String {
    id().unwrap_or_else(|_| "central".to_owned())
}

async fn name() -> laravel::Result<String> {
    Ok(tenant().await?.get("name").unwrap_or_default())
}

async fn remember(request: Request) -> laravel::Result<&'static str> {
    request.session()?.put("secret", whoami().await);
    Ok("remembered")
}

async fn recall(request: Request) -> laravel::Result<String> {
    Ok(request
        .session()?
        .get("secret")
        .unwrap_or_else(|| "nothing".to_owned()))
}

/// Starts a new session with a message for the next request, as a logout does.
async fn sign_out(request: Request) -> laravel::Result<&'static str> {
    let session = request.session()?;
    session.invalidate()?;
    session.put("secret", format!("{} signed out", whoami().await));
    Ok("signed out")
}

fn web(route: &mut Router) {
    route.get("/whoami", whoami);
    route.get("/name", name);
    route.get("/remember", remember);
    route.get("/recall", recall);
    route.get("/sign-out", sign_out);
    route.get("/t/{tenant}/whoami", whoami);
    route.middleware(require_tenant).group(|route| {
        route.get("/tenant-only", whoami);
    });
    route
        .get("/limited", whoami)
        .middleware(throttle("pages", Throttle::per_minute(1)));
    route.middleware(require_central).group(|route| {
        route.get("/central-only", whoami);
    });
}

fn api(route: &mut Router) {
    route.get("/whoami", whoami);
}

/// Routes that keep a session without Tenantry, as the application did before it had Tenantry.
fn before_tenantry(route: &mut Router) {
    let session = route
        .middleware(EncryptCookies::default())
        .middleware(StartSession);
    session.group(|route| {
        route.get("/before-tenantry/remember", remember);
    });
}

/// An application that identifies tenants with `provider`, and has the tenants `acme` and `7`.
fn app(provider: TenantryServiceProvider) -> Application {
    common::configure()
        .with_env(
            "CENTRAL_DOMAINS",
            "app.test:8000, Admin.App.test., [::1]:8000",
        )
        .with_providers(|providers| {
            providers.add(provider);
        })
        .with_routing(|routing, _| {
            routing.web(web).api(api).routes(before_tenantry);
        })
        .refresh_database()
        .seed(async || {
            tenants::create()
                .id(tenant_id("acme"))
                .domain("acme.example.com")
                .domain("acme")
                .data(json!({ "name": "Acme" }))
                .await?;
            tenants::create().id(7).domain("seven.example.com").await?;
            Ok(())
        })
        .create()
}

fn by_domain() -> Application {
    app(TenantryServiceProvider::new().identify(by::domain()))
}

#[laravel::test(app = by_domain)]
async fn a_domain_names_its_tenant(app: Application) {
    let whoami = async |url: &str| app.get(url).await;

    whoami("http://acme.example.com/whoami")
        .await
        .assert_ok()
        .assert_see("acme");
    whoami("http://ACME.example.com:8000/whoami")
        .await
        .assert_see("acme");
    // A full name can end with a dot.
    whoami("http://acme.example.com./whoami")
        .await
        .assert_see("acme");
    whoami("http://app.test./whoami")
        .await
        .assert_see("central");
    whoami("http://app.test.../whoami")
        .await
        .assert_see("central");
    whoami("http://[::1]/whoami").await.assert_see("central");
    whoami("http://seven.example.com/api/whoami")
        .await
        .assert_ok()
        .assert_see("7");
    whoami("http://app.test/whoami")
        .await
        .assert_ok()
        .assert_see("central");
    whoami("http://admin.app.test/whoami")
        .await
        .assert_see("central");
    whoami("http://nobody.example.com/whoami")
        .await
        .assert_not_found();
    whoami("http://acme.app.test/whoami")
        .await
        .assert_not_found();
    app.get("http://acme.example.com/name")
        .await
        .assert_ok()
        .assert_see("Acme");
}

#[laravel::test(app = by_domain)]
async fn a_throttle_counts_each_tenant_apart(app: Application) {
    let acme = "http://acme.example.com/limited";

    app.get(acme).await.assert_ok();
    app.get(acme).await.assert_status(429);
    app.get("http://seven.example.com/limited")
        .await
        .assert_ok();
    app.get("http://app.test/limited").await.assert_ok();
}

#[laravel::test(app = by_domain)]
async fn routes_can_need_a_tenant_or_the_central_application(app: Application) {
    app.get("http://acme.example.com/tenant-only")
        .await
        .assert_ok();
    app.get("http://app.test/tenant-only")
        .await
        .assert_not_found();
    app.get("http://app.test/central-only").await.assert_ok();
    app.get("http://acme.example.com/central-only")
        .await
        .assert_not_found();
}

#[test]
fn a_central_domain_is_a_host_or_a_host_and_a_port() {
    let boots = |domains: &'static str| {
        std::panic::catch_unwind(|| {
            common::configure()
                .with_env("CENTRAL_DOMAINS", domains)
                .with_providers(|providers| {
                    providers.add(TenantryServiceProvider::new().identify(by::domain()));
                })
                .create();
        })
        .is_ok()
    };

    for domains in [
        "app.test",
        "app.test:8000, [::1]:8000",
        "[::1]",
        "127.0.0.1,app.test.",
    ] {
        assert!(boots(domains), "`{domains}` stops the boot");
    }
    let not_hosts = [
        "app.test, ad min.app.test",
        "http://app.test",
        "app.test/admin",
        "user@app.test",
        "app!.test",
        "app_#.test",
        "app.test:port",
        "app.test:0",
        "app.test:+80",
        "app.test:99999",
        "app.test..",
        "::1",
        ":8000",
        ".",
        ", ,",
    ];
    for domains in not_hosts {
        assert!(!boots(domains), "`{domains}` doesn't stop the boot");
    }
}

fn by_subdomain() -> Application {
    app(TenantryServiceProvider::new().identify(by::subdomain()))
}

#[laravel::test(app = by_subdomain)]
async fn a_subdomain_of_a_central_domain_names_its_tenant(app: Application) {
    app.get("http://acme.app.test/whoami")
        .await
        .assert_ok()
        .assert_see("acme");
    app.get("http://app.test/whoami")
        .await
        .assert_ok()
        .assert_see("central");
    app.get("http://nobody.app.test/whoami")
        .await
        .assert_not_found();
    app.get("http://acme.example.com/whoami")
        .await
        .assert_not_found();
    app.get("http://acme.eu.app.test/whoami")
        .await
        .assert_not_found();
    // `admin.app.test` is a central domain below the central domain `app.test`.
    app.get("http://acme.admin.app.test/whoami")
        .await
        .assert_ok()
        .assert_see("acme");
}

fn by_domain_or_subdomain() -> Application {
    app(TenantryServiceProvider::new().identify(by::domain_or_subdomain()))
}

#[laravel::test(app = by_domain_or_subdomain)]
async fn a_domain_or_a_subdomain_names_its_tenant(app: Application) {
    app.get("http://acme.app.test/whoami")
        .await
        .assert_ok()
        .assert_see("acme");
    app.get("http://acme.example.com/whoami")
        .await
        .assert_ok()
        .assert_see("acme");
    app.get("http://app.test/whoami")
        .await
        .assert_ok()
        .assert_see("central");
    app.get("http://nobody.app.test/whoami")
        .await
        .assert_not_found();
}

fn by_path() -> Application {
    app(TenantryServiceProvider::new().identify(by::path()))
}

#[laravel::test(app = by_path)]
async fn a_route_parameter_names_its_tenant(app: Application) {
    app.get("/t/acme/whoami")
        .await
        .assert_ok()
        .assert_see("acme");
    app.get("/t/7/whoami").await.assert_ok().assert_see("7");
    app.get("/t/nobody/whoami").await.assert_not_found();
    app.get("/whoami").await.assert_ok().assert_see("central");
}

fn by_request_data() -> Application {
    app(TenantryServiceProvider::new().identify(by::request_data()))
}

#[laravel::test(app = by_request_data)]
async fn request_data_names_its_tenant(app: Application) {
    let header = app.get("/whoami?tenant=7").header("X-Tenant", "acme");
    header.await.assert_ok().assert_see("acme");
    app.get("/api/whoami?page=2&tenant=7")
        .await
        .assert_ok()
        .assert_see("7");
    let cookie = app
        .get("/whoami")
        .header("cookie", "theme=dark; tenant=acme");
    cookie.await.assert_ok().assert_see("acme");
    app.get("/whoami").await.assert_ok().assert_see("central");

    app.get("/whoami?tenant=nobody").await.assert_not_found();
    let unsafe_id = app.get("/whoami").header("X-Tenant", "x?host=evil.invalid");
    unsafe_id
        .await
        .assert_not_found()
        .assert_dont_see("evil.invalid");
}

/// Text that can't be a tenant ID names no tenant, so it reaches no database.
#[laravel::test(app = by_request_data)]
async fn text_that_cannot_be_a_tenant_id_needs_no_query(app: Application) {
    let statements = common::statements();

    let long = "a".repeat(64);
    for text in ["a%20b", "%00", "x%3Fhost%3Devil.invalid", &long] {
        let url = format!("/api/whoami?tenant={text}");
        app.get(&url).await.assert_not_found();
    }
    assert_eq!(*statements.lock().unwrap(), Vec::<String>::new());

    // A tenant ID that names no tenant needs the query.
    app.get("/api/whoami?tenant=nobody")
        .await
        .assert_not_found();
    assert_ne!(*statements.lock().unwrap(), Vec::<String>::new());
}

/// The first resolver that finds a tenant wins.
fn by_origin_then_query() -> Application {
    let provider = TenantryServiceProvider::new()
        .identify(by::origin())
        .identify(by::query("org"));

    app(provider)
}

#[laravel::test(app = by_origin_then_query)]
async fn resolvers_run_in_order(app: Application) {
    let origin = |origin| app.get("/api/whoami?org=7").header("origin", origin);

    origin("https://acme.example.com:8443")
        .await
        .assert_ok()
        .assert_see("acme");
    origin("https://app.test").await.assert_ok().assert_see("7");
    origin("null").await.assert_ok().assert_see("7");
    origin("https://nobody.example.com")
        .await
        .assert_not_found();
    app.get("/api/whoami")
        .await
        .assert_ok()
        .assert_see("central");
}

/// In the `production` environment, the framework serves the host of `APP_URL` and its
/// subdomains only.
fn by_header_in_production() -> Application {
    common::configure()
        .with_env("APP_ENV", "production")
        .with_env("APP_URL", "https://app.test")
        .with_providers(|providers| {
            providers.add(TenantryServiceProvider::new().identify(by::header("X-Tenant")));
        })
        .with_routing(|routing, _| {
            routing.api(api);
        })
        .create()
}

/// Only a resolver that reads the host makes the application trust every host.
#[laravel::test(app = by_header_in_production)]
async fn a_resolver_that_reads_no_host_trusts_no_other_host(app: Application) {
    app.get("https://app.test/api/whoami")
        .await
        .assert_ok()
        .assert_see("central");
    app.get("https://acme.example.com/api/whoami")
        .await
        .assert_status(400);
}

struct ByApiKey;

impl Resolver for ByApiKey {
    async fn resolve(&self, request: &Request) -> laravel::Result<Option<Tenant>> {
        let Some((tenant, _secret)) = request
            .header("x-api-key")
            .and_then(|key| key.split_once('.'))
        else {
            return Ok(None);
        };

        let tenant = tenant.parse::<TenantId>()?;
        tenants::find_or_fail(tenant).await.map(Some)
    }
}

fn by_api_key() -> Application {
    app(TenantryServiceProvider::new().identify(ByApiKey))
}

#[laravel::test(app = by_api_key)]
async fn an_application_can_write_a_resolver(app: Application) {
    let key = |key| app.get("/api/whoami").header("x-api-key", key);

    key("acme.s3cret").await.assert_ok().assert_see("acme");
    key("nobody.s3cret").await.assert_not_found();
    key("malformed").await.assert_ok().assert_see("central");
}

#[laravel::test(app = by_request_data)]
async fn a_session_stays_with_its_tenant(app: Application) {
    let acme = app.get("/remember?tenant=acme").await;

    let recall = |url| app.get(url).with_cookies_from(&acme);
    recall("/recall?tenant=acme")
        .await
        .assert_ok()
        .assert_see("acme");
    recall("/recall?tenant=7")
        .await
        .assert_ok()
        .assert_see("nothing");
    recall("/recall").await.assert_ok().assert_see("nothing");

    let central = app.get("/remember").await;
    let recall = |url| app.get(url).with_cookies_from(&central);
    recall("/recall").await.assert_ok().assert_see("central");
    recall("/recall?tenant=acme")
        .await
        .assert_ok()
        .assert_see("nothing");
}

/// A session that the application starts again stays with its tenant, with what it holds.
#[laravel::test(app = by_request_data)]
async fn a_session_that_the_application_starts_again_keeps_its_tenant(app: Application) {
    let acme = app.get("/sign-out?tenant=acme").await;
    let central = app.get("/sign-out").await;

    let recall = |url, from| app.get(url).with_cookies_from(from);
    recall("/recall?tenant=acme", &acme)
        .await
        .assert_ok()
        .assert_see("acme signed out");
    recall("/recall?tenant=7", &acme)
        .await
        .assert_ok()
        .assert_see("nothing");
    recall("/recall", &central)
        .await
        .assert_ok()
        .assert_see("central signed out");
}

/// A session from before Tenantry has no owner, so it can be another tenant's.
#[laravel::test(app = by_request_data)]
async fn a_session_without_an_owner_starts_again_empty(app: Application) {
    let older = app.get("/before-tenantry/remember").await;

    let recall = app.get("/recall?tenant=acme").with_cookies_from(&older);
    recall.await.assert_ok().assert_see("nothing");
}

/// Without `CENTRAL_DOMAINS`, the host of `APP_URL` is the central domain.
fn with_the_app_url() -> Application {
    common::configure()
        .with_env("APP_URL", "https://Portal.test:8443")
        .with_providers(|providers| {
            providers.add(TenantryServiceProvider::new().identify(by::subdomain()));
        })
        .with_routing(|routing, _| {
            routing.web(web);
        })
        .refresh_database()
        .create()
}

#[laravel::test(app = with_the_app_url)]
async fn the_app_url_is_the_central_domain(app: Application) -> laravel::Result<()> {
    tenants::create()
        .id(tenant_id("acme"))
        .domain("acme")
        .await?;

    app.get("http://portal.test/whoami")
        .await
        .assert_ok()
        .assert_see("central");
    app.get("http://acme.portal.test/whoami")
        .await
        .assert_ok()
        .assert_see("acme");
    Ok(())
}

#[laravel::test(app = by_domain)]
async fn a_tenant_that_is_down_gets_a_503(app: Application) -> laravel::Result<()> {
    tenants::down(tenant_id("acme")).await?;

    app.get("http://acme.example.com/whoami")
        .await
        .assert_status(503);
    app.get("http://acme.example.com/api/whoami")
        .await
        .assert_status(503);
    app.get("http://seven.example.com/whoami").await.assert_ok();
    app.get("http://app.test/whoami").await.assert_ok();
    // Jobs and commands still reach the tenant.
    assert_eq!(
        laravel_tenantry::run(tenant_id("acme"), whoami).await,
        "acme"
    );
    assert!(tenants::find_or_fail(tenant_id("acme")).await?.down);

    tenants::up(tenant_id("acme")).await?;

    app.get("http://acme.example.com/whoami").await.assert_ok();
    Ok(())
}
