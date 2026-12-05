//! Commands that work on the tenants of the application.

use std::collections::BTreeSet;

use laravel::console::{Console, clap};
use laravel::container::Inject;
use laravel::db::Seeders;
use laravel_database::db::seeders;

use crate::registry::{self, Tenant};
use crate::tenant::Id;
use crate::{Error, database};

/// Run the pending tenant migrations on the tenants' databases.
#[derive(clap::Parser)]
#[command(name = "tenants:migrate")]
pub(crate) struct Migrate {
    /// The IDs of the tenants to migrate. Without an ID, the command migrates every tenant.
    tenants: Vec<String>,
}

#[laravel::console::command]
impl Migrate {
    async fn handle(self, console: &mut Console) -> laravel::Result<u8> {
        let tenants = chosen(&self.tenants).await?;
        if laravel::config()
            .get::<crate::Tenancy>()
            .is_none_or(|tenancy| tenancy.database.is_none())
        {
            return Err(Error::NoTenantDatabase.into());
        }

        let mut outcome = Outcome::default();
        for tenant in &tenants {
            let ran = database::prepare(&Id::new(&tenant.id)?, Some(tenant)).await;
            outcome.show(
                console,
                tenant,
                ran.map(|ran| format!("migrations ran: {ran}.")),
            );
        }
        Ok(outcome.exit_code(console))
    }
}

/// List the tenants and their domains.
#[derive(clap::Parser)]
#[command(name = "tenants:list")]
pub(crate) struct List;

#[laravel::console::command]
impl List {
    async fn handle(self, console: &mut Console) -> laravel::Result<()> {
        let tenants = registry::all().await?;
        if tenants.is_empty() {
            console.info("The application has no tenants.");
            return Ok(());
        }

        let rows = tenants.iter().map(|tenant| {
            let status = if tenant.down { "down" } else { "up" };
            [
                tenant.id.clone(),
                tenant.domains.join(", "),
                status.to_owned(),
            ]
        });
        console.table(["ID", "Domains", "Status"], rows);
        Ok(())
    }
}

/// Take tenants down for maintenance. Each request for them gets a 503.
#[derive(clap::Parser)]
#[command(name = "tenants:down")]
pub(crate) struct Down {
    /// The IDs of the tenants to take down. Without an ID, the command takes every tenant down.
    tenants: Vec<String>,
}

#[laravel::console::command]
impl Down {
    async fn handle(self, console: &mut Console) -> laravel::Result<()> {
        for tenant in chosen(&self.tenants).await? {
            registry::down(&tenant.id).await?;
            console.line(format!("Tenant `{}`: down.", tenant.id));
        }
        Ok(())
    }
}

/// Bring tenants back from maintenance.
#[derive(clap::Parser)]
#[command(name = "tenants:up")]
pub(crate) struct Up {
    /// The IDs of the tenants to bring back. Without an ID, the command brings every tenant back.
    tenants: Vec<String>,
}

#[laravel::console::command]
impl Up {
    async fn handle(self, console: &mut Console) -> laravel::Result<()> {
        for tenant in chosen(&self.tenants).await? {
            registry::up(&tenant.id).await?;
            console.line(format!("Tenant `{}`: up.", tenant.id));
        }
        Ok(())
    }
}

/// Run a seeder as each tenant.
#[derive(clap::Parser)]
#[command(name = "tenants:seed")]
pub(crate) struct Seed {
    /// The seeder to run. Without a name, the command runs the default seeder.
    seeder: Option<String>,
    /// The IDs of the tenants to seed, with commas between them. Without an ID, the command seeds
    /// every tenant.
    #[arg(long, value_delimiter = ',', value_name = "IDS")]
    tenants: Vec<String>,
    /// Run without asking for confirmation in production.
    #[arg(long)]
    force: bool,
}

#[laravel::console::command]
impl Seed {
    async fn handle(self, seeders: Inject<Seeders>, console: &mut Console) -> laravel::Result<u8> {
        let seeder = seeders.find(self.seeder.as_deref())?;
        let tenants = chosen(&self.tenants).await?;
        if !self.force && laravel::config().app.env.is_production() {
            console.warn("The application is in production.");
            let question = console.confirm("Are you sure you want to run this command?");
            if !question.default(false).await? {
                console.info("Command cancelled.");
                return Ok(1);
            }
        }

        let mut outcome = Outcome::default();
        for tenant in tenants {
            let seed = || seeders::run((seeder.run)(), BTreeSet::new(), None);
            let seeded = registry::run(tenant.clone(), seed).await.flatten();
            outcome.show(console, &tenant, seeded.map(|_| "seeded.".to_owned()));
        }
        Ok(outcome.exit_code(console))
    }
}

/// The tenants with the IDs `ids`, or every tenant when `ids` is empty.
async fn chosen(ids: &[String]) -> laravel::Result<Vec<Tenant>> {
    if ids.is_empty() {
        return registry::all().await;
    }

    let mut tenants = Vec::with_capacity(ids.len());
    for id in ids {
        Id::new(id)?;
        tenants.push(registry::known(id.clone()).await?);
    }
    Ok(tenants)
}

/// What a command did for each tenant. A tenant for which the command fails doesn't stop the
/// tenants after it.
#[derive(Default)]
struct Outcome {
    failed: Vec<String>,
}

impl Outcome {
    fn show(&mut self, console: &mut Console, tenant: &Tenant, done: laravel::Result<String>) {
        match done {
            Ok(done) => console.line(format!("Tenant `{}`: {done}", tenant.id)),
            Err(error) => {
                console.error(format!("Tenant `{}`: {error:#}", tenant.id));
                self.failed.push(tenant.id.clone());
            }
        }
    }

    fn exit_code(self, console: &mut Console) -> u8 {
        if self.failed.is_empty() {
            return 0;
        }

        console.error(format!(
            "The command failed for: {}.",
            self.failed.join(", ")
        ));
        1
    }
}
