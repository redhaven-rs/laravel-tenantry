mod common;

use common::tenant_id;

use std::future::IntoFuture;

use common::{Note, assert_stopped, statements, with_databases as create};
use laravel::db::{self, Driver};
use laravel::model::create;
use laravel::testing::prelude::*;
use laravel_tenantry::{Error, TenantryServiceProvider, central, migrate, run, tenants};

async fn bodies() -> laravel::Result<Vec<String>> {
    Note::query().order_by(Note::id).pluck(Note::body).await
}

#[laravel::test(app = create)]
async fn migrate_runs_the_pending_migrations_of_a_tenant(_app: Application) -> laravel::Result<()> {
    tenants::create().id(tenant_id("acme")).await?;
    assert_eq!(migrate(tenant_id("acme")).await?, 0);

    // Only a tenant in the `tenants` table gets a database.
    assert_stopped!(Error::UnknownTenant { .. }, [migrate(tenant_id("globex"))]);
    assert!(db::manager().connection("tenant_globex").is_err());

    assert_eq!(run(tenant_id("acme"), bodies).await?, [""; 0]);
    assert!(run(tenant_id("globex"), bodies).await.is_err());
    assert!(bodies().await.is_err());
    Ok(())
}

#[laravel::test(app = create)]
async fn work_as_a_tenant_migrates_only_a_tenant_that_exists(
    _app: Application,
) -> laravel::Result<()> {
    tenants::create().id(tenant_id("acme")).await?;
    // A process that didn't create the tenant reads its row when work enters it.
    db::manager().remove_connection("tenant_acme");

    assert_stopped!(
        Error::UnknownTenant { .. },
        [run(tenant_id("acme"), || migrate(tenant_id("globex")))]
    );
    assert!(db::manager().connection("tenant_globex").is_err());
    Ok(())
}

#[laravel::test(app = create)]
async fn work_reads_the_row_of_its_tenant_once_to_reach_its_database(
    _app: Application,
) -> laravel::Result<()> {
    let connection =
        || async { Ok::<_, laravel::Error>(db::default_connection()?.name().to_owned()) };
    tenants::create().id(tenant_id("acme")).await?;
    // A process that didn't create the tenant has no connection to its database.
    db::manager().remove_connection("tenant_acme");

    assert_eq!(run(tenant_id("acme"), connection).await?, "tenant_acme");
    let statements = statements();
    assert_eq!(run(tenant_id("acme"), connection).await?, "tenant_acme");
    // The connection stays, so the second work sends nothing to the central database.
    assert_eq!(*statements.lock().unwrap(), [""; 0]);
    Ok(())
}

#[laravel::test(app = create)]
async fn a_second_create_keeps_the_connection_of_the_first(
    _app: Application,
) -> laravel::Result<()> {
    let (one, two) = tokio::join!(
        tenants::create().id(tenant_id("twin")).into_future(),
        tenants::create().id(tenant_id("twin")).into_future()
    );

    let stopped: Vec<_> = [one, two].into_iter().filter_map(Result::err).collect();
    assert_eq!(stopped.len(), 1);
    assert!(matches!(
        stopped[0].downcast_ref(),
        Some(Error::TenantExists { .. })
    ));
    assert_eq!(run(tenant_id("twin"), bodies).await?, [""; 0]);
    Ok(())
}

#[laravel::test(app = create)]
async fn each_tenant_reads_and_writes_its_own_database(_app: Application) -> laravel::Result<()> {
    tenants::create().id(tenant_id("acme")).await?;
    tenants::create().id(42).await?;

    run(tenant_id("acme"), || create!(Note { body: "Buy anvils" })).await?;
    run(42, || {
        create!(Note {
            body: "Sell anvils"
        })
    })
    .await?;
    run(tenant_id("acme"), || {
        create!(Note {
            body: "Paint tunnel"
        })
    })
    .await?;

    assert_eq!(
        run(tenant_id("acme"), bodies).await?,
        ["Buy anvils", "Paint tunnel"]
    );
    assert_eq!(run(42, bodies).await?, ["Sell anvils"]);
    // The closure builds the query as the tenant, so the query uses the tenant's database.
    assert_eq!(run(tenant_id("acme"), || Note::query().count()).await?, 2);
    assert_eq!(run(42, || db::table("notes").count()).await?, 1);
    let (acme, other) = tokio::join!(run(tenant_id("acme"), bodies), run(42, bodies));
    assert_eq!((acme?.len(), other?.len()), (2, 1));
    Ok(())
}

#[laravel::test(app = create)]
#[expect(
    clippy::disallowed_methods,
    reason = "the test checks what a task without `laravel_tenantry::spawn` keeps"
)]
async fn the_default_connection_follows_the_tenant(_app: Application) -> laravel::Result<()> {
    let connection =
        || async { Ok::<_, laravel::Error>(db::default_connection()?.name().to_owned()) };

    for id in ["acme", "42", "007"] {
        tenants::create().id(tenant_id(id)).await?;
    }

    assert_eq!(connection().await?, "app");
    run(tenant_id("acme"), || async {
        assert_eq!(connection().await?, "tenant_acme");
        assert_eq!(run(42, connection).await?, "tenant_42");
        assert_eq!(run(tenant_id("007"), connection).await?, "tenant_007");
        assert_eq!(central(connection).await?, "app");
        assert_eq!(laravel::task::spawn(connection()).await??, "tenant_acme");
        assert_eq!(connection().await?, "tenant_acme");
        Ok(())
    })
    .await
}

#[laravel::test(app = create)]
async fn a_test_has_its_own_copy_of_each_tenants_database(
    _app: Application,
) -> laravel::Result<()> {
    let name = match db::default_connection()?.driver() {
        Driver::Postgres => "SELECT current_database()::text",
        Driver::MySql | Driver::MariaDb => "SELECT CAST(DATABASE() AS CHAR)",
        // Each connection to an in-memory database has a database of its own.
        Driver::Sqlite => return Ok(()),
    };
    let database = || async {
        db::default_connection()?
            .query(name)
            .scalar::<String>()
            .await
    };
    tenants::create().id(tenant_id("acme")).await?;

    // The framework gives each running test a numbered copy of the application's database.
    let central = database().await?.expect("the application has a database");
    let copy = central.rsplit('_').next().unwrap();
    let tenant = run(tenant_id("acme"), database).await?;
    assert_eq!(tenant, Some(format!("tenant_acme_unit_{copy}")));
    Ok(())
}

#[laravel::test(app = create)]
async fn a_database_name_that_the_server_cannot_hold_stops_the_create(
    _app: Application,
) -> laravel::Result<()> {
    // PostgreSQL holds a name of 63 bytes, and MySQL and MariaDB a name of 64 characters. A SQLite
    // file has no such limit.
    let (name, limit) = match db::default_connection()?.driver() {
        Driver::Postgres => ("SELECT current_database()::text", 63),
        Driver::MySql | Driver::MariaDb => ("SELECT CAST(DATABASE() AS CHAR)", 64),
        Driver::Sqlite => return Ok(()),
    };
    let database = || async {
        db::default_connection()?
            .query(name)
            .scalar::<String>()
            .await
    };
    tenants::create().id(tenant_id("a")).await?;
    let named = run(tenant_id("a"), database)
        .await?
        .expect("the tenant has a database");
    // The rest of a name is the prefix, and the part that numbers the test's copy.
    let rest = named.len() - 1;

    let longest = tenant_id("b".repeat(limit - rest));
    tenants::create().id(&longest).await?;
    assert_eq!(
        run(&longest, database).await?.map(|name| name.len()),
        Some(limit)
    );
    let long = tenant_id("c".repeat(limit - rest + 1));
    assert_stopped!(
        Error::LongDatabaseName { .. },
        [tenants::create().id(&long)]
    );
    assert_eq!(tenants::find(&long).await?, None);
    Ok(())
}

/// The queue's `database` connection, its failed jobs, its batches, and the workflow stores.
fn infrastructure_connections() -> Vec<Option<String>> {
    use laravel::config::queue::{ConnectionConfig, FailedJobs};
    use laravel::config::workflow::StoreConfig;

    let config = laravel::config();
    let Some(ConnectionConfig::Database(queue)) = config.queue.connections.get("database") else {
        panic!("the `database` queue connection is a database queue");
    };
    let FailedJobs::Database(failed) = &config.queue.failed else {
        panic!("failed jobs are in a database");
    };
    let mut connections = vec![
        queue.connection.clone(),
        failed.connection.clone(),
        config.queue.batches.connection.clone(),
    ];
    for store in config.workflow.stores.values() {
        if let StoreConfig::Database(store) = store {
            connections.push(store.connection.clone());
        }
    }
    connections
}

fn with_a_connection_for_failed_jobs() -> Application {
    common::configure()
        .with_env("DB_CONNECTION", "app")
        .with_env("DB_QUEUE_FAILED_CONNECTION", "audit")
        .with_providers(|providers| {
            providers
                .add(TenantryServiceProvider::new().tenant_database(common::tenant_migrations()));
        })
        .create()
}

#[laravel::test(app = with_a_connection_for_failed_jobs)]
fn jobs_and_workflow_runs_stay_in_the_central_database(_app: Application) {
    let connections = infrastructure_connections();

    assert!(connections.len() > 3, "{connections:?}");
    for (index, connection) in connections.iter().enumerate() {
        let expected = if index == 1 { "audit" } else { "app" };
        assert_eq!(connection.as_deref(), Some(expected), "{connections:?}");
    }
}

#[laravel::test(app = common::create)]
fn jobs_follow_the_default_connection_without_a_tenant_database(_app: Application) {
    assert!(infrastructure_connections().iter().all(Option::is_none));
}

/// Each tenant uses typed options for the application's own database, not a URL.
fn with_typed_options() -> Application {
    use laravel::config::database::Source;
    use laravel::db::sqlx::{mysql, postgres, sqlite};
    use std::str::FromStr;

    let typed = |_: &laravel_tenantry::Tenant| {
        let mut connection = db::manager()
            .configuration("app")
            .expect("the application's connection");
        let Source::Url(url) = connection.source.clone() else {
            return connection;
        };
        let mysql = |url: &str| mysql::MySqlConnectOptions::from_str(url).expect("a MySQL URL");
        connection.source = match url.split_once(':').map(|(scheme, _)| scheme) {
            Some("postgres" | "postgresql") => Source::Postgres(
                postgres::PgConnectOptions::from_str(&url).expect("a PostgreSQL URL"),
            ),
            Some("mysql") => Source::MySql(mysql(&url)),
            Some("mariadb") => Source::MariaDb(mysql(&url.replacen("mariadb", "mysql", 1))),
            _ => {
                Source::Sqlite(sqlite::SqliteConnectOptions::from_str(&url).expect("a SQLite URL"))
            }
        };
        connection
    };
    common::with_provider(
        TenantryServiceProvider::new()
            .tenant_database(common::tenant_migrations())
            .tenant_connection(typed),
    )
}

#[laravel::test(app = with_typed_options)]
async fn a_tenant_whose_connection_isnt_a_url_uses_its_database_as_it_is(
    _app: Application,
) -> laravel::Result<()> {
    tenants::create().id(tenant_id("acme")).await?;
    assert_eq!(migrate(tenant_id("acme")).await?, 0);

    run(tenant_id("acme"), || create!(Note { body: "Buy anvils" })).await?;
    assert_eq!(run(tenant_id("acme"), bodies).await?, ["Buy anvils"]);
    Ok(())
}
