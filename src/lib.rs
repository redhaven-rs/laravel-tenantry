//! Multi-tenancy for Laravel for Rust.
//!
//! [`run`] runs work as a tenant, such as the rest of a request. The tenant's data can live in the
//! application's database, in a database of its own, or in both:
//!
//! - **One database.** Tenant rows share tables and carry a `tenant_id`. Name those tables with
//!   [`TenantryServiceProvider::tenant_table`], and filter queries with [`scope`]. A query on a
//!   tenant table that doesn't filter on its `tenant_id` fails before it reaches the database.
//! - **A database for each tenant.** Describe the databases with
//!   [`TenantryServiceProvider::tenant_database`]. In [`run`], the tenant's database is the
//!   default connection, and [`migrate`] builds it.
//!
//! [`central`] runs work that spans tenants.

mod database;
mod guard;
mod tenant;

use std::panic::Location;
use std::sync::Arc;

use laravel::config::database::ConnectionConfig;
use laravel::config::{Config, Env};
use laravel::container::{Container, Registrar};
use laravel::db::{DatabaseManager, Migrations};
use laravel::errors::Status;
use laravel::foundation::ServiceProvider;

use self::database::Database;
pub use self::database::migrate;
use self::guard::Guard;
pub use self::tenant::{central, id, run, scope};

/// Sets up tenancy for an application.
///
/// ```no_run
/// use laravel::Application;
/// use laravel_tenantry::TenantryServiceProvider;
///
/// Application::configure().with_providers(|providers| {
///     providers.add(TenantryServiceProvider::new().tenant_table("projects"));
/// });
/// ```
#[derive(Default)]
pub struct TenantryServiceProvider {
    tenancy: Tenancy,
}

/// How the application keeps its tenants apart. It's a configuration section, so that [`run`] can
/// read it from any code of the application.
#[derive(Clone, Default)]
struct Tenancy {
    tables: Vec<String>,
    database: Option<Database>,
}

impl TenantryServiceProvider {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Marks `table` as a table of the application's database whose rows belong to a tenant
    /// through a `tenant_id` column.
    ///
    /// A statement on the table must then compare `tenant_id` with a value, as [`scope`] does, and
    /// an insert must set it. A statement that doesn't fails with an [`Error`] before it reaches
    /// the database, unless it runs in [`central`]. An update or delete of one row by its `id`
    /// also passes, because that is how a model saves and deletes itself.
    #[must_use]
    pub fn tenant_table(mut self, table: impl Into<String>) -> Self {
        self.tenancy.tables.push(table.into());
        self
    }

    /// Gives each tenant a database of its own. `connection` returns how to reach the database of
    /// the tenant with the given ID, and `migrations` build it when you call [`migrate`].
    ///
    /// ```ignore
    /// use laravel::config::database::ConnectionConfig;
    /// use laravel_tenantry::TenantryServiceProvider;
    ///
    /// TenantryServiceProvider::new().tenant_database(
    ///     laravel::db::migrations!("database/migrations/tenant"),
    ///     |tenant| ConnectionConfig::new(format!("sqlite://storage/tenants/{tenant}.sqlite?mode=rwc")),
    /// );
    /// ```
    ///
    /// Each tenant's connection stays open once [`run`] has used it, so give `connection` a small
    /// `max_connections` when the application has many tenants.
    #[must_use]
    pub fn tenant_database(
        mut self,
        migrations: Migrations,
        connection: impl Fn(&str) -> ConnectionConfig + Send + Sync + 'static,
    ) -> Self {
        self.tenancy.database = Some(Database {
            migrations,
            connection: Arc::new(connection),
        });
        self
    }
}

impl ServiceProvider for TenantryServiceProvider {
    fn config(&self, config: &mut Config, _: &Env) {
        config.set(self.tenancy.clone());
    }

    fn register(&self, app: &mut Registrar) {
        if self.tenancy.database.is_some() {
            app.commands().add::<database::Migrate>();
        }
    }

    async fn boot(&self, app: &Container) -> laravel::Result<()> {
        if !self.tenancy.tables.is_empty() {
            let guard = Guard::new(self.tenancy.tables.clone());
            app.resolve::<DatabaseManager>()
                .await?
                .before_executing(move |query| guard.check(query));
        }

        Ok(())
    }
}

/// Why tenancy stopped some work.
#[derive(Debug, thiserror::Error, Status)]
#[status(500)]
pub enum Error {
    /// [`id`] ran outside [`run`].
    #[error("no tenant is active; run this work in `laravel_tenantry::run`")]
    NoTenant,
    /// [`id`] asked for a type that the tenant's ID isn't.
    #[error("the tenant ID `{id}` isn't of the requested type")]
    MismatchedId {
        id: String,
        source: serde_json::Error,
    },
    /// [`migrate`] ran in an application without a
    /// [tenant database](TenantryServiceProvider::tenant_database).
    #[error(
        "the application has no tenant database; call `TenantryServiceProvider::tenant_database`"
    )]
    NoTenantDatabase,
    /// A statement used a tenant table outside both [`run`] and [`central`].
    #[error(
        "the statement at {location} uses the tenant table `{table}`, but no tenant is active; run it in \
         `laravel_tenantry::run`, or in `laravel_tenantry::central`"
    )]
    Outside {
        table: String,
        location: &'static Location<'static>,
    },
    /// A read, update, or delete of a tenant table had no `tenant_id` condition.
    #[error(
        "the query at {location} uses the tenant table `{table}` without a `tenant_id` condition; build it inside \
         `laravel_tenantry::run` with `laravel_tenantry::scope`, or run it in `laravel_tenantry::central`"
    )]
    Unscoped {
        table: String,
        location: &'static Location<'static>,
    },
    /// An insert into a tenant table set no `tenant_id`.
    #[error("the insert at {location} into the tenant table `{table}` sets no `tenant_id`")]
    UnscopedInsert {
        table: String,
        location: &'static Location<'static>,
    },
    /// A statement on a tenant table can't be checked for a tenant, such as a `truncate`.
    #[error(
        "the statement at {location} on the tenant table `{table}` can't be checked for a tenant; run it in \
         `laravel_tenantry::central`"
    )]
    Unchecked {
        table: String,
        location: &'static Location<'static>,
    },
}
