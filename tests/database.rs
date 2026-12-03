mod common;

use laravel::db;
use laravel::model::{create, model};
use laravel::testing::prelude::*;
use laravel_tenantry::{TenantryServiceProvider, central, migrate, run};

#[model]
pub struct Note {
    pub id: i64,
    pub body: String,
}

/// An application in which each tenant has a database of its own.
fn create() -> Application {
    common::configure()
        .with_providers(|providers| {
            let migrations = laravel::db::migrations!("tests/migrations/tenant");
            providers.add(
                TenantryServiceProvider::new().tenant_database(migrations, |_| common::memory()),
            );
        })
        .create()
}

async fn bodies() -> laravel::Result<Vec<String>> {
    Note::query().order_by(Note::id).pluck(Note::body).await
}

#[laravel::test(app = create)]
async fn migrate_builds_the_database_of_a_tenant(_app: Application) -> laravel::Result<()> {
    assert_eq!(migrate("acme").await?, 1);
    assert_eq!(migrate("acme").await?, 0);

    assert_eq!(run("acme", bodies()).await?, [""; 0]);
    assert!(run("globex", bodies()).await.is_err());
    assert!(bodies().await.is_err());
    Ok(())
}

#[laravel::test(app = create)]
async fn each_tenant_reads_and_writes_its_own_database(_app: Application) -> laravel::Result<()> {
    migrate("acme").await?;
    migrate(42).await?;

    run("acme", create!(Note { body: "Buy anvils" })).await?;
    run(
        42,
        create!(Note {
            body: "Sell anvils"
        }),
    )
    .await?;
    run(
        "acme",
        create!(Note {
            body: "Paint tunnel"
        }),
    )
    .await?;

    assert_eq!(run("acme", bodies()).await?, ["Buy anvils", "Paint tunnel"]);
    assert_eq!(run(42, bodies()).await?, ["Sell anvils"]);
    let (acme, other) = tokio::join!(run("acme", bodies()), run(42, bodies()));
    assert_eq!((acme?.len(), other?.len()), (2, 1));
    Ok(())
}

#[laravel::test(app = create)]
async fn the_default_connection_follows_the_tenant(_app: Application) -> laravel::Result<()> {
    let connection =
        || async { Ok::<_, laravel::Error>(db::default_connection()?.name().to_owned()) };

    assert_eq!(connection().await?, "app");
    run("acme", async {
        assert_eq!(connection().await?, "tenant_acme");
        assert_eq!(run(42, connection()).await?, "tenant_42");
        assert_eq!(central(connection()).await?, "app");
        assert_eq!(laravel::task::spawn(connection()).await??, "tenant_acme");
        assert_eq!(connection().await?, "tenant_acme");
        Ok(())
    })
    .await
}

#[laravel::test(app = create)]
async fn the_command_migrates_the_tenants_it_names(app: Application) -> laravel::Result<()> {
    app.command("tenants:migrate acme 42")
        .await
        .assert_successful()
        .assert_output_contains("Tenant `acme`: migrations ran: 1.")
        .assert_output_contains("Tenant `42`: migrations ran: 1.");

    run(
        42,
        create!(Note {
            body: "Sell anvils"
        }),
    )
    .await?;
    assert_eq!(run(42, bodies()).await?, ["Sell anvils"]);
    assert_eq!(migrate("acme").await?, 0);
    Ok(())
}
