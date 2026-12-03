//! A database of its own for each tenant.

use std::sync::Arc;

use laravel::config::database::ConnectionConfig;
use laravel::console::{Console, clap};
use laravel::db::{self, Migrations};
use laravel_database::db::migrations::Migrator;
use serde::Serialize;

use crate::tenant::{self, Id};
use crate::{Error, Tenancy};

/// How to reach a tenant's database, and the migrations that build it.
#[derive(Clone)]
pub(crate) struct Database {
    pub(crate) migrations: Migrations,
    pub(crate) connection: Arc<dyn Fn(&str) -> ConnectionConfig + Send + Sync>,
}

/// Registers the connection to the database of tenant `id`, and returns the connection's name.
/// Returns `None` when tenants have no database of their own.
pub(crate) fn connect(id: &Id) -> Option<String> {
    let config = laravel::config();
    let database = config.get::<Tenancy>()?.database.as_ref()?;
    let name = format!("tenant_{id}");
    let manager = db::manager();
    if manager.connection(&name).is_err() {
        manager.add_connection(name.clone(), (database.connection)(&id.to_string()));
    }

    Some(name)
}

/// The name of the application's own connection, when tenants have a database of their own.
pub(crate) fn central() -> Option<String> {
    let config = laravel::config();
    config.get::<Tenancy>()?.database.as_ref()?;

    Some(config.database.default.clone())
}

/// Runs the pending tenant migrations on the database of the tenant with the ID `tenant`, and
/// returns how many migrations ran. Call it when you create a tenant, and after you add a tenant
/// migration.
///
/// The database must exist. SQLite creates its file when the connection URL ends in `?mode=rwc`.
///
/// # Errors
///
/// Returns an error when the application has no
/// [tenant database](crate::TenantryServiceProvider::tenant_database), or when a migration fails.
///
/// # Panics
///
/// Panics if `tenant` doesn't serialize to a string or an integer.
pub async fn migrate(tenant: impl Serialize) -> laravel::Result<usize> {
    tenant::run(tenant, migrate_current()).await
}

async fn migrate_current() -> laravel::Result<usize> {
    let config = laravel::config();
    let Some(database) = config
        .get::<Tenancy>()
        .and_then(|tenancy| tenancy.database.as_ref())
    else {
        return Err(Error::NoTenantDatabase.into());
    };
    let migrator = Migrator {
        connection: db::default_connection()?,
        migrations: &database.migrations,
    };

    migrator.migrate(|_| {}).await
}

/// Run the pending tenant migrations on the databases of the given tenants.
#[derive(clap::Parser)]
#[command(name = "tenants:migrate")]
pub(crate) struct Migrate {
    /// The IDs of the tenants to migrate.
    #[arg(required = true)]
    tenants: Vec<String>,
}

#[laravel::console::command]
impl Migrate {
    async fn handle(self, console: &mut Console) -> laravel::Result<()> {
        for tenant in &self.tenants {
            let ran = tenant::run_as(Id::parse(tenant), migrate_current()).await?;
            console.line(format!("Tenant `{tenant}`: migrations ran: {ran}."));
        }

        Ok(())
    }
}
