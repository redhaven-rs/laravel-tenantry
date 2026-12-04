// Each test file uses a part of this module.
#![allow(dead_code, unused_imports, unused_macros)]

use std::sync::{Arc, Mutex};

use laravel::config::database::ConnectionConfig;
use laravel::db;
use laravel::foundation::ApplicationBuilder;
use laravel::model::{Draft, HasMany, Hooks, model, row};
use laravel::testing::prelude::*;
use laravel_tenantry::TenantryServiceProvider;

#[model]
pub struct User {
    pub id: i64,
    pub name: String,
    #[has_many(filter = laravel_tenantry::scope(Project::tenant_id))]
    pub projects: HasMany<Project>,
    #[has_many]
    pub unscoped_projects: HasMany<Project>,
}

#[model(hooks)]
pub struct Project {
    pub id: i64,
    pub tenant_id: i64,
    pub user_id: i64,
    pub name: String,
}

impl Hooks for Project {
    async fn creating(project: &mut Draft<Self>) -> laravel::Result<()> {
        project.set(Project::tenant_id, laravel_tenantry::id()?);

        Ok(())
    }
}

/// An application with one database, in which `projects` is a tenant table.
pub fn create() -> Application {
    configure()
        .with_providers(|providers| {
            providers.add(TenantryServiceProvider::new().tenant_table("projects"));
        })
        .create()
}

pub fn configure() -> ApplicationBuilder {
    Application::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_config(|config, _| {
            config.database.default = "app".into();
            config.database.add_connection("app", memory());
        })
}

laravel::db::migrations!(pub fn tenant_migrations = "tests/migrations/tenant");

#[model]
pub struct Note {
    pub id: i64,
    pub body: String,
}

/// An application in which each tenant has a database of its own, and the central database has
/// the `tenants` table.
pub fn with_databases() -> Application {
    with_provider(TenantryServiceProvider::new().tenant_database(tenant_migrations()))
}

pub fn with_provider(provider: TenantryServiceProvider) -> Application {
    configure()
        .with_providers(|providers| {
            providers.add(provider);
        })
        .refresh_database()
        .create()
}

/// A new, empty SQLite database for each connection that uses this configuration.
pub fn memory() -> ConnectionConfig {
    let mut connection = ConnectionConfig::new("sqlite::memory:");
    connection.max_connections = 1;
    connection
}

/// Taylor has Alpha and Beta in tenant 1 and Gamma in tenant 2. Abigail has no project.
pub async fn seed() -> laravel::Result<()> {
    let connection = db::default_connection()?;
    connection
        .schema()
        .create("users", |table| {
            table.id();
            table.string("name");
        })
        .await?;
    connection
        .schema()
        .create("projects", |table| {
            table.id();
            table.big_integer("tenant_id");
            table.big_integer("user_id");
            table.string("name");
        })
        .await?;
    User::insert(row!([User { name: "Taylor" }, User { name: "Abigail" }])).await?;
    let project = |tenant_id, name: &str| {
        row!(Project {
            tenant_id,
            user_id: 1,
            name
        })
    };
    Project::insert([project(1, "Alpha"), project(1, "Beta"), project(2, "Gamma")]).await?;

    Ok(())
}

/// The names of the projects of every tenant.
pub async fn names() -> laravel::Result<Vec<String>> {
    laravel_tenantry::central(|| Project::query().order_by(Project::id).pluck(Project::name)).await
}

/// The statements that reach the database from now on.
pub fn statements() -> Arc<Mutex<Vec<String>>> {
    let statements = Arc::new(Mutex::new(Vec::new()));
    db::listen({
        let statements = Arc::clone(&statements);
        move |query| statements.lock().unwrap().push(query.sql.clone())
    });
    statements
}

/// Asserts that each piece of work fails with the given [`laravel_tenantry::Error`].
macro_rules! assert_stopped {
    ($error:pat, [$($work:expr),* $(,)?]) => {
        $(
            let error = $work.await.err().expect(concat!(stringify!($work), " wasn't stopped"));
            assert!(
                matches!(error.downcast_ref::<laravel_tenantry::Error>(), Some($error)),
                "{}: {error}",
                stringify!($work)
            );
        )*
    };
}
pub(crate) use assert_stopped;
