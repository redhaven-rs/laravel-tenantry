mod common;

use common::tenant_id;

use common::{Note, tenant_migrations};
use laravel::config::database::ConnectionConfig;
use laravel::db::{self, seeder, values};
use laravel::foundation::ApplicationBuilder;
use laravel::model::create;
use laravel::testing::prelude::*;
use laravel_tenantry::{Tenant, TenantryServiceProvider, central, run, tenants};
use serde_json::json;

#[seeder]
async fn welcome() -> laravel::Result<()> {
    create!(Note { body: "Welcome" }).await?;
    Ok(())
}

fn app() -> Application {
    configure().refresh_database().create()
}

/// The application of [`app`], in the `production` environment. A test there can't refresh a
/// database, so the central database is a new SQLite database in memory.
fn in_production() -> Application {
    configure()
        .with_env("APP_ENV", "production")
        .with_config(|config, _| {
            let mut central = ConnectionConfig::new("sqlite::memory:");
            central.max_connections = 1;
            config.database.add_connection("app", central);
        })
        .create()
}

/// An application whose tenants can name their own database in `data`.
fn configure() -> ApplicationBuilder {
    let connection = |tenant: &Tenant| {
        let url = tenant
            .get("database")
            .unwrap_or("sqlite::memory:".to_owned());
        let mut connection = ConnectionConfig::new(url);
        connection.max_connections = 1;
        connection
    };
    let provider = TenantryServiceProvider::new()
        .tenant_database(tenant_migrations())
        .tenant_connection(connection);

    common::configure()
        .with_providers(|providers| {
            providers.add(provider);
        })
        .with_seeders(|seeders, _| {
            seeders.discover(env!("CARGO_CRATE_NAME"));
        })
}

/// A tenant that is in the `tenants` table, and whose database isn't built.
async fn unbuilt(id: &str, data: serde_json::Value) -> laravel::Result<()> {
    central(|| db::table("tenants").insert(values! { id: id, data: &data })).await?;
    Ok(())
}

async fn notes() -> laravel::Result<Vec<String>> {
    Note::query().pluck(Note::body).await
}

#[laravel::test(app = app)]
async fn migrate_builds_the_databases_of_the_tenants_it_names(
    app: Application,
) -> laravel::Result<()> {
    unbuilt("acme", json!({})).await?;
    unbuilt("42", json!({})).await?;
    unbuilt("globex", json!({})).await?;

    app.command("tenants:migrate acme 42")
        .await
        .assert_successful()
        .assert_output_contains("Tenant `acme`: migrations ran: 1.")
        .assert_output_contains("Tenant `42`: migrations ran: 1.")
        .assert_output_missing("globex");

    assert_eq!(run(42, notes).await?, [""; 0]);
    assert!(run(tenant_id("globex"), notes).await.is_err());
    Ok(())
}

#[laravel::test(app = app)]
async fn migrate_without_an_id_migrates_every_tenant(app: Application) -> laravel::Result<()> {
    tenants::create().id(tenant_id("acme")).await?;
    unbuilt("globex", json!({})).await?;

    app.command("tenants:migrate")
        .await
        .assert_successful()
        .assert_output_contains("Tenant `acme`: migrations ran: 0.")
        .assert_output_contains("Tenant `globex`: migrations ran: 1.");
    Ok(())
}

#[laravel::test(app = app)]
async fn migrate_refuses_a_tenant_that_does_not_exist(app: Application) -> laravel::Result<()> {
    unbuilt("acme", json!({})).await?;

    app.command("tenants:migrate acme 007")
        .await
        .assert_failed()
        .assert_error_output_contains("the tenant `007` doesn't exist")
        .assert_output_missing("acme");

    assert!(run(tenant_id("acme"), notes).await.is_err());
    Ok(())
}

#[laravel::test(app = app)]
async fn a_tenant_that_fails_does_not_stop_the_others(app: Application) -> laravel::Result<()> {
    unbuilt(
        "acme",
        json!({ "database": "sqlite:///tenantry/no/such/directory/acme.sqlite" }),
    )
    .await?;
    unbuilt("globex", json!({})).await?;

    app.command("tenants:migrate")
        .await
        .assert_failed()
        .assert_output_contains("Tenant `globex`: migrations ran: 1.")
        .assert_error_output_contains("Tenant `acme`:")
        .assert_error_output_contains("The command failed for: acme.");
    Ok(())
}

#[laravel::test(app = app)]
async fn list_shows_the_tenants_and_their_domains(app: Application) -> laravel::Result<()> {
    app.command("tenants:list")
        .await
        .assert_successful()
        .assert_error_output_contains("The application has no tenants.");

    tenants::create()
        .id(tenant_id("acme"))
        .domain("acme.test")
        .domain("acme.example.com")
        .await?;
    tenants::create().id(tenant_id("globex")).await?;

    app.command("tenants:list")
        .await
        .assert_successful()
        .assert_output_contains("acme.test, acme.example.com")
        .assert_output_contains("globex");
    Ok(())
}

#[laravel::test(app = app)]
async fn seed_runs_a_seeder_as_each_tenant(app: Application) -> laravel::Result<()> {
    tenants::create().id(tenant_id("acme")).await?;
    tenants::create().id(tenant_id("globex")).await?;
    tenants::create().id(tenant_id("initech")).await?;

    app.command("tenants:seed welcome --tenants=acme,globex")
        .await
        .assert_successful()
        .assert_output_contains("Tenant `acme`: seeded.");

    assert_eq!(run(tenant_id("acme"), notes).await?, ["Welcome"]);
    assert_eq!(run(tenant_id("globex"), notes).await?, ["Welcome"]);
    assert_eq!(run(tenant_id("initech"), notes).await?, [""; 0]);

    app.command("tenants:seed welcome")
        .await
        .assert_successful();
    assert_eq!(run(tenant_id("initech"), notes).await?, ["Welcome"]);
    app.command("tenants:seed missing").await.assert_failed();
    Ok(())
}

#[laravel::test(app = in_production)]
async fn seed_in_production_asks_first_without_force(app: Application) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    tenants::create().id(tenant_id("acme")).await?;
    let question = "Are you sure you want to run this command?";

    app.command("tenants:seed welcome")
        .expects_confirmation(question, false)
        .await
        .assert_exit_code(1)
        .assert_error_output_contains("Command cancelled.");
    assert_eq!(run(tenant_id("acme"), notes).await?, [""; 0]);

    app.command("tenants:seed welcome")
        .expects_confirmation(question, true)
        .await
        .assert_successful();
    assert_eq!(run(tenant_id("acme"), notes).await?, ["Welcome"]);

    // With `--force`, the command asks nothing. A question here would get its default answer, no.
    app.command("tenants:seed welcome --force")
        .await
        .assert_successful();
    assert_eq!(run(tenant_id("acme"), notes).await?, ["Welcome", "Welcome"]);
    Ok(())
}

#[laravel::test(app = app)]
async fn down_and_up_change_the_tenants_that_they_name(app: Application) -> laravel::Result<()> {
    tenants::create().id(tenant_id("acme")).await?;
    tenants::create().id(tenant_id("globex")).await?;
    let down = async || {
        let tenants = tenants::all().await?;
        Ok::<_, laravel::Error>(tenants.iter().map(|tenant| tenant.down).collect::<Vec<_>>())
    };

    app.command("tenants:down acme")
        .await
        .assert_successful()
        .assert_output_contains("Tenant `acme`: down.");
    assert_eq!(down().await?, [true, false]);
    app.command("tenants:list")
        .await
        .assert_output_contains("down");

    app.command("tenants:down").await.assert_successful();
    assert_eq!(down().await?, [true, true]);

    app.command("tenants:up")
        .await
        .assert_successful()
        .assert_output_contains("Tenant `globex`: up.");
    assert_eq!(down().await?, [false, false]);

    app.command("tenants:down nobody")
        .await
        .assert_failed()
        .assert_error_output_contains("the tenant `nobody` doesn't exist");
    Ok(())
}
