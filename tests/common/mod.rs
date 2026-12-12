#![allow(
    dead_code,
    unused_imports,
    unused_macros,
    reason = "each test file uses a part of this module"
)]

use std::future::{IntoFuture, poll_fn};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Arc, Mutex};
use std::task::Poll;

use laravel::config::database::ConnectionConfig;
use laravel::db;
use laravel::foundation::ApplicationBuilder;
use laravel::model::{Draft, HasMany, Hooks, create, model, row};
use laravel::testing::prelude::*;
use laravel_tenantry::{TenantId, TenantryServiceProvider};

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
    #[expect(
        clippy::unused_async_trait_impl,
        reason = "the trait declares the hook async"
    )]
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
        .refresh_database()
        .create()
}

pub fn configure() -> ApplicationBuilder {
    Application::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_migrations(app_migrations())
        .with_config(|config, _| {
            config.database.default = "app".into();
            config.database.add_connection("app", memory());
        })
}

laravel::db::migrations!(pub fn app_migrations = "tests/migrations/app");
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

/// The database of the application. `TENANTRY_TEST_DATABASE` holds the URL of a PostgreSQL, MySQL,
/// or MariaDB database. Without it, each connection gets a new, empty SQLite database.
pub fn memory() -> ConnectionConfig {
    if let Ok(url) = std::env::var("TENANTRY_TEST_DATABASE") {
        return ConnectionConfig::new(url);
    }
    let mut connection = ConnectionConfig::new("sqlite::memory:");
    connection.max_connections = 1;
    connection
}

/// Taylor has Alpha and Beta in tenant 1 and Gamma in tenant 2. Abigail has no project. Returns
/// Taylor.
pub async fn seed() -> laravel::Result<User> {
    let taylor = create!(User { name: "Taylor" }).await?;
    create!(User { name: "Abigail" }).await?;
    let project = |tenant_id, name: &str| {
        row!(Project {
            tenant_id,
            user_id: taylor.id,
            name
        })
    };
    Project::insert([project(1, "Alpha"), project(1, "Beta"), project(2, "Gamma")]).await?;

    Ok(taylor)
}

/// The ID of the project with the name `name`. A database gives the next test other IDs.
pub async fn project(name: &str) -> laravel::Result<i64> {
    let ids = Project::query().filter(Project::name.eq(name));
    let ids = laravel_tenantry::central(|| ids.pluck(Project::id)).await?;
    Ok(ids[0])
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

/// The tenant's ID that `text` names. A test's IDs are valid, so it panics on one that isn't.
pub fn tenant_id(text: impl AsRef<str>) -> TenantId {
    text.as_ref().parse().unwrap()
}

/// The message of the panic that `work` ends in, or `None` when it ends without one. The
/// framework's database assertions panic when they fail.
pub async fn panic_of(work: impl IntoFuture<Output = ()>) -> Option<String> {
    let mut work = Box::pin(work.into_future());
    poll_fn(
        |cx| match catch_unwind(AssertUnwindSafe(|| work.as_mut().poll(cx))) {
            Ok(Poll::Ready(())) => Poll::Ready(None),
            Ok(Poll::Pending) => Poll::Pending,
            Err(panic) => Poll::Ready(Some(match panic.downcast::<String>() {
                Ok(message) => *message,
                Err(panic) => format!("{:?}", panic.downcast_ref::<&str>()),
            })),
        },
    )
    .await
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
