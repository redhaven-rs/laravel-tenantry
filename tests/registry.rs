mod common;

use common::tenant_id;

use common::{Note, assert_stopped, tenant_migrations, with_databases, with_provider};
use laravel::config::database::ConnectionConfig;
use laravel::config::filesystems::LocalDisk;
use laravel::event::Event;
use laravel::str::Uuid;
use laravel::testing::prelude::*;
use laravel::{event, storage};
use laravel_tenantry::{
    Error, Tenant, TenantCreated, TenantDeleted, TenantEntered, TenantId, TenantUpdated,
    TenantryServiceProvider, by, central, path, run, tenant, tenants,
};
use serde_json::json;

async fn notes() -> laravel::Result<u64> {
    Note::query().count().await
}

#[laravel::test(app = with_databases)]
async fn create_keeps_the_tenant_and_builds_its_database(_app: Application) -> laravel::Result<()> {
    let events = event::fake();

    let acme = tenants::create()
        .id(tenant_id("acme"))
        .domain("Acme.Example.com")
        .domain("acme.test")
        .data(json!({ "name": "Acme", "seats": 5 }))
        .await?;

    assert_eq!(acme.id, "acme");
    assert_eq!(acme.domains, ["acme.example.com", "acme.test"]);
    assert_eq!(acme.get::<String>("name").as_deref(), Some("Acme"));
    assert_eq!(acme.get::<u32>("seats"), Some(5));
    assert_eq!(acme.get::<u32>("name"), None);
    assert_eq!(acme.get::<String>("plan"), None);
    assert_eq!(tenants::find(tenant_id("acme")).await?, Some(acme.clone()));
    assert_eq!(run(tenant_id("acme"), notes).await?, 0);
    events.assert_dispatched_where::<TenantCreated>(|event| event.tenant == acme);
    Ok(())
}

/// On a server, a test never drops a database, and a new UUID would leave one in each run.
fn without_databases() -> Application {
    with_provider(TenantryServiceProvider::new().identify(by::domain()))
}

#[laravel::test(app = without_databases)]
async fn create_gives_a_tenant_a_new_uuid_without_an_id(_app: Application) -> laravel::Result<()> {
    let one = tenants::create().domain("one.test").await?;
    let two = tenants::create().await?;

    let version = |id: &TenantId| {
        id.as_str()
            .parse::<Uuid>()
            .map(|uuid| uuid.get_version_num())
    };
    assert_eq!((version(&one.id), version(&two.id)), (Ok(4), Ok(4)));
    assert_ne!(one.id, two.id);
    assert_eq!(tenants::for_domain("one.test").await?, Some(one.clone()));
    assert_eq!(run(&two.id, tenant).await?, two);
    Ok(())
}

#[laravel::test(app = with_databases)]
async fn the_registry_finds_tenants_from_inside_a_tenant(_app: Application) -> laravel::Result<()> {
    let globex = tenants::create()
        .id(tenant_id("globex"))
        .domain("globex.test")
        .await?;
    let acme = tenants::create().id(tenant_id("acme")).await?;

    run(tenant_id("acme"), async || {
        assert_eq!(tenants::all().await?, [acme.clone(), globex.clone()]);
        assert_eq!(
            tenants::for_domain("GLOBEX.test").await?,
            Some(globex.clone())
        );
        assert_eq!(tenants::for_domain("acme.test").await?, None);
        assert_eq!(tenants::find(tenant_id("initech")).await?, None);
        assert_eq!(
            tenants::create().id(tenant_id("initech")).await?.data,
            json!({})
        );
        Ok::<_, laravel::Error>(())
    })
    .await?;

    assert_eq!(tenants::all().await?.len(), 3);
    Ok(())
}

#[laravel::test(app = with_databases)]
async fn create_refuses_a_tenant_or_a_domain_that_exists(_app: Application) -> laravel::Result<()> {
    tenants::create()
        .id(tenant_id("acme"))
        .domain("acme.test")
        .await?;

    assert_stopped!(
        Error::TenantExists { .. },
        [tenants::create().id(tenant_id("acme"))]
    );
    assert_stopped!(
        Error::DomainTaken { .. },
        [tenants::create()
            .id(tenant_id("globex"))
            .domain("globex.test")
            .domain("acme.test")]
    );

    assert_eq!(tenants::all().await?.len(), 1);
    Ok(())
}

/// An application in which another create of the tenant `twin` wins while a create of it builds
/// the database, as another process can.
fn with_a_twin() -> Application {
    let provider = TenantryServiceProvider::new().tenant_database(tenant_migrations());
    common::configure()
        .with_events(|events, _| {
            events.listen(async |event: Event<TenantEntered>| {
                if event.id == "twin" && tenants::find(tenant_id("twin")).await?.is_none() {
                    tenants::create().id(tenant_id("twin")).await?;
                }
                Ok(())
            });
        })
        .with_providers(|providers| {
            providers.add(provider);
        })
        .refresh_database()
        .create()
}

/// The tenant that wins has the connection, so the create that loses keeps it.
#[laravel::test(app = with_a_twin)]
async fn a_create_that_another_create_wins_keeps_the_connection(
    _app: Application,
) -> laravel::Result<()> {
    assert_stopped!(
        Error::TenantExists { .. },
        [tenants::create().id(tenant_id("twin"))]
    );

    assert!(laravel::db::manager().connection("tenant_twin").is_ok());
    assert_eq!(run(tenant_id("twin"), notes).await?, 0);
    Ok(())
}

#[laravel::test(app = with_databases)]
async fn tenant_returns_the_tenant_that_the_work_runs_as(_app: Application) -> laravel::Result<()> {
    let acme = tenants::create()
        .id(tenant_id("acme"))
        .data(json!({ "name": "Acme" }))
        .await?;

    assert_eq!(run(tenant_id("acme"), tenant).await?, acme);
    assert_stopped!(Error::NoTenant, [tenant(), central(tenant)]);
    assert_stopped!(
        Error::UnknownTenant { .. },
        [run(tenant_id("globex"), tenant)]
    );
    Ok(())
}

#[laravel::test(app = with_databases)]
async fn up_and_down_of_a_tenant_already_so_succeed(_app: Application) -> laravel::Result<()> {
    tenants::create().id(tenant_id("acme")).await?;

    tenants::up(tenant_id("acme")).await?;
    tenants::down(tenant_id("acme")).await?;
    tenants::down(tenant_id("acme")).await?;

    assert!(tenants::find_or_fail(tenant_id("acme")).await?.down);
    assert_stopped!(
        Error::UnknownTenant { .. },
        [
            tenants::up(tenant_id("globex")),
            tenants::down(tenant_id("globex"))
        ]
    );
    Ok(())
}

#[laravel::test(app = with_databases)]
async fn delete_removes_the_tenant(_app: Application) -> laravel::Result<()> {
    storage::fake("local")?;
    storage::fake("public")?;
    tenants::create()
        .id(tenant_id("acme"))
        .domain("acme.test")
        .await?;
    let globex = tenants::create()
        .id(tenant_id("globex"))
        .domain("globex.test")
        .await?;
    let events = event::fake();

    tenants::delete(tenant_id("acme")).await?;

    assert_eq!(tenants::all().await?, [globex]);
    assert_eq!(tenants::for_domain("acme.test").await?, None);
    events.assert_dispatched_where::<TenantDeleted>(|event| event.tenant.id == "acme");
    assert_stopped!(
        Error::UnknownTenant { .. },
        [tenants::delete(tenant_id("acme"))]
    );

    // The domain is free again.
    tenants::create()
        .id(tenant_id("acme"))
        .domain("acme.test")
        .await?;
    Ok(())
}

#[laravel::test(app = with_databases)]
async fn delete_removes_the_tenants_files_from_each_disk(_app: Application) -> laravel::Result<()> {
    let local = storage::fake("local")?;
    let public = storage::fake("public")?;
    tenants::create().id(tenant_id("acme")).await?;
    tenants::create().id(tenant_id("globex")).await?;
    run(tenant_id("acme"), || async {
        local.put(&path("photos/old.png"), "acme").await?;
        public.put(&path("logo.png"), "acme").await
    })
    .await?;
    run(tenant_id("globex"), || async {
        local.put(&path("photos/old.png"), "globex").await
    })
    .await?;

    tenants::delete(tenant_id("acme")).await?;

    // A new tenant with the same ID gets none of the files.
    tenants::create().id(tenant_id("acme")).await?;
    let seen = run(tenant_id("acme"), || async {
        Ok::<_, laravel::Error>((
            local.exists(&path("photos/old.png")).await?,
            public.exists(&path("logo.png")).await?,
        ))
    })
    .await?;
    assert_eq!(seen, (false, false));
    local
        .assert_contents("tenants/globex/photos/old.png", "globex")
        .await;
    Ok(())
}

/// A file where the root of the disk `blocked` needs a directory, so the disk fails.
const BLOCK: &str = concat!(env!("CARGO_TARGET_TMPDIR"), "/blocked-disk");

fn with_a_blocked_disk() -> Application {
    let _ = std::fs::remove_dir_all(BLOCK);
    std::fs::write(BLOCK, "").unwrap();
    common::configure()
        .with_config(|config, _| {
            let root = format!("{BLOCK}/root");
            config.filesystems.add_disk("blocked", LocalDisk::new(root));
        })
        .with_providers(|providers| {
            providers.add(TenantryServiceProvider::new().tenant_database(tenant_migrations()));
        })
        .refresh_database()
        .create()
}

#[laravel::test(app = with_a_blocked_disk)]
async fn a_delete_that_fails_keeps_the_tenant_for_a_second_delete(
    _app: Application,
) -> laravel::Result<()> {
    let local = storage::fake("local")?;
    storage::fake("public")?;
    let acme = tenants::create()
        .id(tenant_id("acme"))
        .domain("acme.test")
        .await?;
    run(tenant_id("acme"), || async {
        local.put(&path("photos/old.png"), "acme").await
    })
    .await?;
    let events = event::fake();

    assert!(tenants::delete(tenant_id("acme")).await.is_err());

    // The ID isn't free while a disk can still hold the tenant's files.
    let kept = Tenant { down: true, ..acme };
    assert_eq!(tenants::find(tenant_id("acme")).await?, Some(kept));
    assert_stopped!(
        Error::TenantExists { .. },
        [tenants::create().id(tenant_id("acme"))]
    );
    events.assert_not_dispatched::<TenantDeleted>();

    std::fs::remove_file(BLOCK)?;
    tenants::delete(tenant_id("acme")).await?;

    assert_eq!(tenants::find(tenant_id("acme")).await?, None);
    events.assert_dispatched_where::<TenantDeleted>(|event| event.tenant.id == "acme");
    local.assert_missing("tenants/acme/photos/old.png").await;
    Ok(())
}

#[laravel::test(app = with_databases)]
async fn a_tenant_changes_its_data_and_its_domains(_app: Application) -> laravel::Result<()> {
    tenants::create()
        .id(tenant_id("globex"))
        .domain("globex.test")
        .await?;
    tenants::create()
        .id(tenant_id("acme"))
        .domain("acme.test")
        .data(json!({ "plan": "free" }))
        .await?;
    let events = event::fake();

    let acme = tenants::update(tenant_id("acme"), |data| data["seats"] = json!(5)).await?;
    assert_eq!(acme.get::<String>("plan").as_deref(), Some("free"));
    assert_eq!(acme.get::<u32>("seats"), Some(5));
    events.assert_dispatched_where::<TenantUpdated>(|event| event.tenant == acme);

    let acme = tenants::add_domain(tenant_id("acme"), "Shop.Acme.test").await?;
    assert_eq!(acme.domains, ["acme.test", "shop.acme.test"]);
    assert_eq!(tenants::for_domain("shop.acme.test").await?, Some(acme));
    assert_stopped!(
        Error::DomainTaken { .. },
        [
            tenants::add_domain(tenant_id("acme"), "globex.test"),
            tenants::add_domain(tenant_id("acme"), "ACME.test"),
        ]
    );

    // A central domain serves the application itself.
    let add = async |domain: &str| {
        tenants::add_domain(tenant_id("acme"), domain)
            .await
            .map(drop)
    };
    let create = async |domain: &str| {
        tenants::create()
            .id(tenant_id("initech"))
            .domain(domain)
            .await
            .map(drop)
    };
    for domain in ["LOCALHOST", "localhost."] {
        assert_stopped!(Error::CentralDomain { .. }, [add(domain), create(domain)]);
    }
    // A domain is text that the host of a request can be.
    let not_hosts = [
        "",
        ".",
        "acme.test:8000",
        " acme.test",
        "acme.test\t",
        "a/b",
    ];
    let long_label = format!("{}.test", "a".repeat(64));
    let long_name = [&"a".repeat(63); 4].map(String::as_str).join(".");
    let not_names = [
        ".acme.test",
        "acme..test",
        "localhost..",
        &long_label,
        &long_name,
    ];
    for domain in not_hosts.into_iter().chain(not_names) {
        assert_stopped!(Error::InvalidDomain { .. }, [add(domain), create(domain)]);
    }
    assert_eq!(tenants::find(tenant_id("initech")).await?, None);

    // The dot that can end a full name isn't a part of the domain.
    let acme = tenants::add_domain(tenant_id("acme"), "Full.Acme.test.").await?;
    assert_eq!(
        acme.domains,
        ["acme.test", "shop.acme.test", "full.acme.test"]
    );
    assert_eq!(tenants::for_domain("FULL.acme.test.").await?, Some(acme));
    tenants::remove_domain(tenant_id("acme"), "full.acme.test.").await?;

    // A row that an earlier version stored as it was written can still go.
    let old = laravel::db::values! { domain: "Old.Acme.test.", tenant_id: "acme" };
    central(|| laravel::db::table("domains").insert(old)).await?;
    let acme = tenants::remove_domain(tenant_id("acme"), "Old.Acme.test.").await?;
    assert_eq!(acme.domains, ["acme.test", "shop.acme.test"]);

    // One call removes one row: the row with the text as written, when the tenant has it.
    let old = laravel::db::values! { domain: "Acme.Test.", tenant_id: "acme" };
    central(|| laravel::db::table("domains").insert(old)).await?;
    let acme = tenants::remove_domain(tenant_id("acme"), "Acme.Test.").await?;
    assert_eq!(acme.domains, ["acme.test", "shop.acme.test"]);

    // A tenant removes only its own domains.
    assert_stopped!(
        Error::UnknownDomain { .. },
        [tenants::remove_domain(tenant_id("acme"), "globex.test")]
    );
    assert_eq!(
        tenants::for_domain("globex.test").await?.unwrap().id,
        "globex"
    );
    let acme = tenants::remove_domain(tenant_id("acme"), "ACME.test").await?;
    assert_eq!(acme.domains, ["shop.acme.test"]);
    assert_eq!(tenants::for_domain("acme.test").await?, None);
    assert_eq!(tenants::find(tenant_id("acme")).await?, Some(acme));

    assert_stopped!(
        Error::UnknownTenant { .. },
        [
            tenants::update(tenant_id("initech"), |_| {}),
            tenants::add_domain(tenant_id("initech"), "initech.test"),
            tenants::remove_domain(tenant_id("initech"), "initech.test"),
        ]
    );
    Ok(())
}

fn with_small_pools() -> Application {
    let provider = TenantryServiceProvider::new().tenant_database(common::tenant_migrations());
    common::configure()
        .with_env("TENANT_DATABASE_MAX_CONNECTIONS", "2")
        .with_providers(|providers| {
            providers.add(provider);
        })
        .refresh_database()
        .create()
}

#[test]
#[should_panic(expected = "TENANT_DATABASE_MAX_CONNECTIONS")]
fn a_tenant_needs_a_connection() {
    let provider = TenantryServiceProvider::new().tenant_database(common::tenant_migrations());
    common::configure()
        .with_env("TENANT_DATABASE_MAX_CONNECTIONS", "0")
        .with_providers(|providers| {
            providers.add(provider);
        })
        .create();
}

#[laravel::test(app = with_small_pools)]
async fn a_setting_limits_the_connections_of_a_tenant(_app: Application) -> laravel::Result<()> {
    tenants::create().id(tenant_id("acme")).await?;
    run(tenant_id("acme"), notes).await?;

    let manager = laravel::db::manager();
    assert_eq!(manager.configuration("tenant_acme")?.max_connections, 2);
    assert_ne!(manager.configuration("app")?.max_connections, 2);
    Ok(())
}

#[laravel::test(app = with_databases)]
async fn work_as_an_unknown_tenant_leaves_no_connection(_app: Application) -> laravel::Result<()> {
    tenants::create().id(tenant_id("acme")).await?;
    let registered = |name| laravel::db::manager().connection(name).is_ok();

    assert_eq!(run(tenant_id("acme"), notes).await?, 0);
    assert!(run(tenant_id("ghost"), notes).await.is_err());

    assert!(registered("tenant_acme"));
    assert!(!registered("tenant_ghost"));
    Ok(())
}

fn with_an_app_url() -> Application {
    common::configure()
        .with_env("APP_URL", "https://portal.example.com:8443")
        .create()
}

#[laravel::test(app = with_an_app_url)]
fn a_url_is_on_the_first_domain_of_the_tenant(_app: Application) {
    let tenant = |domains: &[&str]| Tenant {
        id: tenant_id("acme"),
        data: json!({}),
        domains: domains.iter().map(|domain| (*domain).to_owned()).collect(),
        down: false,
    };
    let acme = tenant(&["acme.test", "acme.example.com"]);

    assert_eq!(
        acme.url("/invoices?page=2").as_deref(),
        Some("https://acme.test:8443/invoices?page=2")
    );
    assert_eq!(
        acme.url("invoices").as_deref(),
        Some("https://acme.test:8443/invoices")
    );
    assert_eq!(acme.url("").as_deref(), Some("https://acme.test:8443"));
    assert_eq!(
        acme.url("https://portal.example.com:8443/invoices/5")
            .as_deref(),
        Some("https://acme.test:8443/invoices/5")
    );
    assert_eq!(
        acme.url("http://localhost").as_deref(),
        Some("https://acme.test:8443")
    );
    assert_eq!(
        tenant(&["acme"]).url("/invoices").as_deref(),
        Some("https://acme.portal.example.com:8443/invoices")
    );
    assert_eq!(tenant(&[]).url("/invoices"), None);
}

fn with_an_ipv6_app_url() -> Application {
    common::configure()
        .with_env("APP_URL", "http://[::1]")
        .create()
}

/// The colons of an IPv6 address in `APP_URL` start no port.
#[laravel::test(app = with_an_ipv6_app_url)]
fn a_url_takes_no_port_from_an_ipv6_address(_app: Application) {
    let acme = Tenant {
        id: tenant_id("acme"),
        data: json!({}),
        domains: vec!["acme.test".to_owned()],
        down: false,
    };

    assert_eq!(
        acme.url("/invoices").as_deref(),
        Some("http://acme.test/invoices")
    );
}

/// An application whose tenants name their own database in `data`.
fn with_connections() -> Application {
    let connection = |tenant: &Tenant| {
        let url: String = tenant
            .get("database")
            .expect("the tenant names its database");
        let mut connection = ConnectionConfig::new(url);
        connection.max_connections = 1;
        connection
    };

    with_provider(
        TenantryServiceProvider::new()
            .tenant_connection(connection)
            .tenant_database(common::tenant_migrations()),
    )
}

#[laravel::test(app = with_connections)]
async fn tenant_connection_gets_the_tenant(_app: Application) -> laravel::Result<()> {
    tenants::create()
        .id(tenant_id("acme"))
        .data(json!({ "database": "sqlite::memory:" }))
        .await?;

    assert_eq!(run(tenant_id("acme"), notes).await?, 0);
    Ok(())
}

#[laravel::test(app = with_connections)]
async fn a_tenant_whose_database_cannot_be_built_is_not_kept(
    _app: Application,
) -> laravel::Result<()> {
    let missing = json!({ "database": "sqlite:///tenantry/no/such/directory/acme.sqlite" });

    assert!(
        tenants::create()
            .id(tenant_id("acme"))
            .data(missing)
            .await
            .is_err()
    );

    assert_eq!(tenants::find(tenant_id("acme")).await?, None);
    Ok(())
}

#[laravel::test(app = with_connections)]
async fn work_as_a_tenant_that_does_not_exist_reaches_no_database(
    _app: Application,
) -> laravel::Result<()> {
    tenants::create()
        .id(tenant_id("acme"))
        .data(json!({ "database": "sqlite::memory:" }))
        .await?;

    assert!(run(tenant_id("globex"), notes).await.is_err());
    assert!(
        run(tenant_id("globex"), || laravel::db::table("tenants")
            .count())
        .await
        .is_err()
    );
    assert_eq!(run(tenant_id("acme"), notes).await?, 0);
    Ok(())
}
