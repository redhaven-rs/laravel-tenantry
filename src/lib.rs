//! Multi-tenancy for Laravel for Rust.
//!
//! [`run`] runs work as a tenant, such as the rest of a request. The tenant's data can live in the
//! application's database, in a database of its own, or in both:
//!
//! - **One database.** Tenant rows share tables and carry a `tenant_id`. Name those tables with
//!   [`TenantryServiceProvider::tenant_table`], and filter queries with [`scope`]. A query on a
//!   tenant table that doesn't filter on its `tenant_id` fails before it reaches the database.
//!   A [`TenantTable`] gives the column another name. A [`TenantModel`] gives its table, sets
//!   its tenant on create, and has the query of the current tenant. A handler takes [`Ours`]
//!   for a tenant model that a route parameter names.
//! - **A database for each tenant.** Describe the databases with
//!   [`TenantryServiceProvider::tenant_database`]. In [`run`], the tenant's database is the
//!   default connection, and [`migrate`] builds it.
//!
//! [`central`] runs work that spans tenants.
//!
//! [`TenantryServiceProvider::identify`] finds the tenant of each request, and [`tenants`] holds the
//! tenants that the application knows.

#![warn(
    missing_docs,
    unreachable_pub,
    clippy::allow_attributes,
    clippy::dbg_macro,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::let_underscore_must_use,
    clippy::panic,
    clippy::print_stderr,
    clippy::print_stdout,
    clippy::todo,
    clippy::unimplemented,
    clippy::unwrap_used
)]

mod binding;
mod commands;
mod database;
mod guard;
mod host;
mod identify;
pub mod impersonation;
mod model;
mod registry;
mod tenant;

use std::num::NonZeroU32;
use std::panic::Location;
use std::sync::Arc;

use laravel::config::database::ConnectionConfig;
use laravel::config::{Config, Env};
use laravel::container::{Container, Registrar};
use laravel::db::{DatabaseManager, Migrations};
use laravel::errors::Status;
use laravel::foundation::ServiceProvider;

pub use self::binding::Ours;
use self::database::Database;
use self::guard::Guard;
pub use self::guard::TenantTable;
use self::identify::{By, Stored};
pub use self::identify::{Resolver, by, require_central, require_tenant, throttle};
pub use self::model::{TenantHooks, TenantModel, TenantScope, hooks, tenant_model};
pub use self::registry::{
    TenantCreated, TenantDeleted, TenantUpdated, in_tenant, migrate, run, tenant,
};
pub use self::tenant::{
    Tenant, TenantEntered, TenantId, TenantLeft, central, channel, id, is, key, path, scope, spawn,
};

/// The tenants that the application knows. They live in the `tenants` and `domains` tables of
/// the application's own database, which Tenantry's migration creates.
pub mod tenants {
    pub use crate::registry::{
        Create, add_domain, all, create, delete, down, find, find_or_fail, for_domain,
        remove_domain, up, update,
    };
}

laravel::db::migrations!(fn registry_migrations = "database/migrations");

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
    connection_before_tenant_database: Option<database::Resolver>,
    any_host: bool,
}

#[derive(Clone, Default)]
struct Tenancy {
    tables: Vec<TenantTable>,
    database: Option<Database>,
    resolvers: Vec<Arc<dyn Stored>>,
    central_domains: Option<Vec<host::Host>>,
}

impl TenantryServiceProvider {
    /// A provider with no tenant tables, no tenant database, and no resolvers. Its methods add
    /// them.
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
    ///
    /// A [`TenantTable`] names other columns:
    ///
    /// ```
    /// use laravel_tenantry::{TenantTable, TenantryServiceProvider};
    ///
    /// TenantryServiceProvider::new()
    ///     .tenant_table("projects")
    ///     .tenant_table(TenantTable::new("documents").column("team_id").key("uuid"));
    /// ```
    #[must_use]
    pub fn tenant_table(mut self, table: impl Into<TenantTable>) -> Self {
        self.tenancy.tables.push(table.into());
        self
    }

    /// Marks the table of the [tenant model](TenantModel) `M` as a tenant table, with the model's
    /// tenant column and key, as [`tenant_table`](Self::tenant_table) does.
    ///
    /// ```no_run
    /// use laravel::model::model;
    /// use laravel_tenantry::TenantryServiceProvider;
    ///
    /// #[laravel_tenantry::tenant_model(column = team_id)]
    /// #[model]
    /// pub struct Document {
    ///     #[key]
    ///     pub uuid: String,
    ///     pub team_id: i64,
    /// }
    ///
    /// TenantryServiceProvider::new().tenant_model::<Document>();
    /// ```
    #[must_use]
    pub fn tenant_model<M: TenantModel>(self) -> Self {
        let table = TenantTable::new(M::META.table)
            .column(M::COLUMN.name())
            .key(M::META.key.name());
        self.tenant_table(table)
    }

    /// Finds the tenant of each request in the `web` and `api` groups, and runs the request as
    /// that tenant. [`by`] has the resolvers.
    ///
    /// ```no_run
    /// use laravel_tenantry::{TenantryServiceProvider, by};
    ///
    /// TenantryServiceProvider::new()
    ///     .identify(by::domain())
    ///     .identify(by::header("X-Tenant"));
    /// ```
    ///
    /// The resolvers run in the order of the calls, and the first one that finds a tenant wins.
    /// A request that names a tenant that doesn't exist gets a 404. A request that names no
    /// tenant runs in [`central`], so put [`require_tenant`] on the routes of the tenants.
    ///
    /// The central domains serve the application itself. They are the host of `APP_URL`, or the
    /// hosts in `CENTRAL_DOMAINS`, with commas between them.
    ///
    /// A session stays with the tenant that started it. With a resolver that reads the host,
    /// the application trusts every host, because a host without a tenant gets a 404.
    #[must_use]
    pub fn identify(mut self, resolver: impl Resolver) -> Self {
        self.any_host |= By::reads_host(&resolver);
        self.tenancy.resolvers.push(Arc::new(resolver));
        self
    }

    /// Gives each tenant a database of its own, which `migrations` build.
    ///
    /// ```ignore
    /// use laravel_tenantry::TenantryServiceProvider;
    ///
    /// laravel::db::migrations!(fn tenant_migrations = "database/migrations/tenant");
    ///
    /// TenantryServiceProvider::new().tenant_database(tenant_migrations());
    /// ```
    ///
    /// A tenant uses the application's own connection, with the database `tenant_` and its ID,
    /// such as `tenant_acme`. `TENANT_DATABASE_PREFIX` replaces `tenant_`. One process opens as
    /// many connections to a tenant's database as to the application's own, unless
    /// `TENANT_DATABASE_MAX_CONNECTIONS` gives another number. The application's connection must
    /// be a URL, as `DATABASE_URL` is. For another connection, call
    /// [`tenant_connection`](Self::tenant_connection).
    ///
    /// [`tenants::create`] creates and migrates the database of a new tenant.
    #[must_use]
    pub fn tenant_database(mut self, migrations: Migrations) -> Self {
        self.tenancy.database = Some(Database {
            migrations,
            connection: self.connection_before_tenant_database.take(),
            prefix: "tenant_".to_owned(),
            max_connections: None,
        });
        self
    }

    /// Replaces the connection that [`tenant_database`](Self::tenant_database) gives a tenant,
    /// for a tenant whose database is on another server or has its own credentials.
    ///
    /// ```ignore
    /// TenantryServiceProvider::new()
    ///     .tenant_database(tenant_migrations())
    ///     .tenant_connection(|tenant| {
    ///         let host: String = tenant.get("database_host").unwrap_or("db".to_owned());
    ///         ConnectionConfig::new(format!("postgres://app@{host}/tenant_{}", tenant.id))
    ///     });
    /// ```
    ///
    /// `connection` runs once for each tenant, when the tenant's database is first used. The
    /// tenant must be in the `tenants` table.
    #[must_use]
    pub fn tenant_connection(
        mut self,
        connection: impl Fn(&Tenant) -> ConnectionConfig + Send + Sync + 'static,
    ) -> Self {
        let connection: database::Resolver = Arc::new(connection);
        match &mut self.tenancy.database {
            Some(database) => database.connection = Some(connection),
            None => self.connection_before_tenant_database = Some(connection),
        }
        self
    }
}

impl ServiceProvider for TenantryServiceProvider {
    fn config(&self, config: &mut Config, env: &Env) {
        let mut tenancy = self.tenancy.clone();
        if let Some(domains) = env.get::<host::CentralDomains>("CENTRAL_DOMAINS") {
            tenancy.central_domains = Some(domains.0);
        }
        if let Some(database) = &mut tenancy.database {
            if let Some(prefix) = env.get("TENANT_DATABASE_PREFIX") {
                database.prefix = prefix;
            }
            let max_connections = env.get::<NonZeroU32>("TENANT_DATABASE_MAX_CONNECTIONS");
            database.max_connections = max_connections.map(NonZeroU32::get);
            keep_central(config);
        }
        config.set(tenancy);
    }

    fn register(&self, app: &mut Registrar) {
        let identifies = !self.tenancy.resolvers.is_empty();
        if identifies || self.tenancy.database.is_some() {
            app.migrations().add(registry_migrations());
            app.commands().add::<commands::List>();
            app.commands().add::<commands::Seed>();
            app.commands().add::<commands::Down>();
            app.commands().add::<commands::Up>();
        }
        if self.tenancy.database.is_some() {
            app.commands().add::<commands::Migrate>();
        }
        if identifies {
            let middleware = app.middleware();
            if self.any_host {
                middleware.trust_hosts(["*"]);
            }
            middleware.web(|web| {
                web.prepend(identify::identify)
                    .append(identify::keep_sessions_apart);
            });
            middleware.api(|api| {
                api.prepend(identify::identify);
            });
        }
    }

    async fn boot(&self, app: &Container) -> laravel::Result<()> {
        if !self.tenancy.tables.is_empty() {
            let guard = Guard::new(self.tenancy.tables.clone());
            app.resolve::<DatabaseManager>()
                .await?
                .before_executing(move |query| guard::check(&guard, query));
        }

        Ok(())
    }
}

fn keep_central(config: &mut Config) {
    use laravel::config::queue::{ConnectionConfig as Queue, FailedJobs};
    use laravel::config::workflow::StoreConfig as Store;

    let central_connection = || config.database.default.clone();
    for queue in config.queue.connections.values_mut() {
        if let Queue::Database(queue) = queue {
            queue.connection.get_or_insert_with(central_connection);
        }
    }
    if let FailedJobs::Database(failed) = &mut config.queue.failed {
        failed.connection.get_or_insert_with(central_connection);
    }
    config
        .queue
        .batches
        .connection
        .get_or_insert_with(central_connection);
    for store in config.workflow.stores.values_mut() {
        if let Store::Database(store) = store {
            store.connection.get_or_insert_with(central_connection);
        }
    }
}

/// Why tenancy stopped some work.
#[derive(Debug, thiserror::Error, Status)]
pub enum Error {
    /// [`id`] ran outside [`run`].
    #[error("no tenant is active; run this work in `laravel_tenantry::run`")]
    NoTenant,
    /// [`id`] asked for a type that the tenant's ID isn't.
    #[error("the tenant ID `{id}` isn't of the requested type")]
    MismatchedId {
        /// The tenant's ID.
        id: TenantId,
    },
    /// A tenant ID can't name a database. The message leaves the ID out, because it can come from
    /// outside the application.
    #[error("a tenant ID has 1 to 63 letters, digits, `-`, or `_`")]
    InvalidId,
    /// No tenant has this ID.
    #[error("the tenant `{id}` doesn't exist")]
    #[status(404)]
    UnknownTenant {
        /// The ID that names no tenant.
        id: TenantId,
    },
    /// A request names a tenant that doesn't exist. The message leaves the name out, because it
    /// comes from outside the application.
    #[error("the request is for a tenant that doesn't exist")]
    #[status(404)]
    Unidentified,
    /// A request is for a tenant that is [down](tenants::down) for maintenance.
    #[error("the tenant is down for maintenance")]
    #[status(503)]
    Down,
    /// [`impersonation::finish`] got a token that doesn't exist, that expired, that was used, or
    /// that is for another tenant.
    #[error("the impersonation token isn't valid")]
    #[status(403)]
    InvalidImpersonation,
    /// [`tenants::create`] got the ID of a tenant that exists.
    #[error("the tenant `{id}` already exists")]
    #[status(409)]
    TenantExists {
        /// The ID of the tenant that exists.
        id: TenantId,
    },
    /// [`tenants::create`] or [`tenants::add_domain`] got text that can't be the host of a
    /// request, such as a domain with a port or a space.
    #[error(
        "the domain `{domain}` isn't a host name: labels of 1 to 63 letters, digits, `-`, or `_`, \
         with a `.` between them, and 253 characters at most"
    )]
    #[status(422)]
    InvalidDomain {
        /// The text that isn't a host name.
        domain: String,
    },
    /// [`tenants::create`] or [`tenants::add_domain`] got a central domain, which serves the
    /// application itself.
    #[error("the domain `{domain}` is a central domain, so it can't serve a tenant")]
    #[status(409)]
    CentralDomain {
        /// The central domain.
        domain: String,
    },
    /// [`tenants::remove_domain`] got a domain that doesn't serve the tenant.
    #[error("the domain `{domain}` doesn't serve the tenant")]
    #[status(404)]
    UnknownDomain {
        /// The domain that doesn't serve the tenant.
        domain: String,
    },
    /// [`tenants::create`] or [`tenants::add_domain`] got a domain that serves a tenant.
    #[error("the domain `{domain}` already serves a tenant")]
    #[status(409)]
    DomainTaken {
        /// The domain that already serves a tenant.
        domain: String,
    },
    /// Tenantry reads and replaces the database name in a connection's URL, and the connection
    /// isn't a URL that names a database.
    #[error(
        "the database connection isn't a URL that names a database, such as `DATABASE_URL`; give each tenant its \
         connection with `TenantryServiceProvider::tenant_connection`"
    )]
    NotAUrl,
    /// [`migrate`] ran in an application without a
    /// [tenant database](TenantryServiceProvider::tenant_database).
    #[error(
        "the application has no tenant database; call `TenantryServiceProvider::tenant_database`"
    )]
    NoTenantDatabase,
    /// A tenant migration called [`migrate`], [`tenants::create`], [`tenants::delete`], or
    /// [`tenants::up`]. The migrations hold the lock on their tenant's database, and work that
    /// holds one tenant's lock and waits for another could wait for a process that waits for it.
    #[error(
        "a tenant migration can't migrate, create, delete, or bring up a tenant, because the migrations hold the \
         lock on their tenant's database; do that work after the migrations"
    )]
    MigratesInMigration,
    /// [`tenants::up`] found a tenant database without each tenant migration, such as the
    /// database of a [delete](tenants::delete) that failed after its drop. The tenant stays down.
    #[error(
        "the tenant `{id}` stays down, because its database doesn't have each tenant migration; delete the \
         tenant again, or migrate it with `tenants:migrate {id}`"
    )]
    #[status(409)]
    Unmigrated {
        /// The ID of the tenant that stays down.
        id: TenantId,
    },
    /// MySQL or MariaDB gave no lock on a tenant's database to migrate it or to drop it.
    #[error("another process held the lock on the tenant's migrations for a day")]
    MigrationLock,
    /// The server can't name the tenant's database.
    #[error(
        "the database name `{database}` is longer than the server's limit of {limit}; \
         use a shorter tenant ID or a shorter `TENANT_DATABASE_PREFIX`"
    )]
    LongDatabaseName {
        /// The name that is too long.
        database: String,
        /// The length of the longest name that the server keeps.
        limit: usize,
    },
    /// A statement used a tenant table outside both [`run`] and [`central`].
    #[error(
        "the statement at {location} uses the tenant table `{table}`, but no tenant is active; run it in \
         `laravel_tenantry::run`, or in `laravel_tenantry::central`"
    )]
    Outside {
        /// The tenant table.
        table: String,
        /// The place in the application's code that ran the statement.
        location: &'static Location<'static>,
    },
    /// A read, update, or delete of a tenant table had no condition on its tenant column.
    /// A query built before [`run`] has none, because [`scope`] reads the tenant when it is called.
    #[error(
        "the query at {location} uses the tenant table `{table}` without a `{column}` condition; `scope` reads \
         the tenant when it is called, so a query built before `run` has none; build the query in the closure \
         of `laravel_tenantry::run` with `laravel_tenantry::scope`, or run it in `laravel_tenantry::central`"
    )]
    Unscoped {
        /// The tenant table.
        table: String,
        /// The tenant column of the table.
        column: String,
        /// The place in the application's code that ran the statement.
        location: &'static Location<'static>,
    },
    /// An insert into a tenant table didn't set its tenant column.
    #[error("the insert at {location} into the tenant table `{table}` sets no `{column}`")]
    UnscopedInsert {
        /// The tenant table.
        table: String,
        /// The tenant column of the table.
        column: String,
        /// The place in the application's code that ran the statement.
        location: &'static Location<'static>,
    },
    /// A statement on a tenant table can't be checked for a tenant, such as a `truncate`.
    #[error(
        "the statement at {location} on the tenant table `{table}` can't be checked for a tenant; run it in \
         `laravel_tenantry::central`"
    )]
    Unchecked {
        /// The tenant table.
        table: String,
        /// The place in the application's code that ran the statement.
        location: &'static Location<'static>,
    },
}
