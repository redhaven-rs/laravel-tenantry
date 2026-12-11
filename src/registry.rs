//! The tenants that the application knows, and the domains that serve them. Both live in the
//! application's own database, in the `tenants` and `domains` tables.

use std::pin::Pin;
use std::sync::Arc;

use laravel::db::{self, Condition, col, values};
use laravel::event::Event;
use laravel::{storage, str};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;

use crate::identify::{self, Host};
use crate::tenant::{self, Scope};
use crate::{Error, TenantId, central, database};

/// A tenant of the application.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Tenant {
    /// The ID that [`run`](crate::run) takes. It also names the tenant's database.
    pub id: TenantId,
    /// What the application keeps about the tenant, such as its name or its plan.
    pub data: Value,
    /// The domains that serve the tenant, oldest first.
    pub domains: Vec<String>,
    /// Whether the tenant is [down](down) for maintenance.
    pub down: bool,
}

impl Tenant {
    /// Returns the value that [`data`](Self::data) holds under `key`, or `None` when it holds no
    /// such value or the value isn't a `T`.
    #[must_use]
    pub fn get<T: DeserializeOwned>(&self, key: &str) -> Option<T> {
        T::deserialize(self.data.get(key)?).ok()
    }

    /// Returns the URL of `location` on the tenant's first domain, with the scheme and the port
    /// of `APP_URL`. `location` is a path, or a URL of the application, such as `route!` returns.
    /// Outside a request, the framework builds each URL from `APP_URL`, which no tenant serves.
    ///
    /// ```no_run
    /// # async fn example() -> laravel::Result<()> {
    /// let tenant = laravel_tenantry::tenant().await?;
    /// let invoices = tenant.url("/invoices");
    /// # Ok(())
    /// # }
    /// ```
    ///
    /// A domain without a dot is a subdomain of the host of `APP_URL`. It returns `None` when
    /// the tenant has no domain.
    #[must_use]
    pub fn url(&self, location: &str) -> Option<String> {
        let domain = self.domains.first()?;
        let app_url = &laravel::config().app.url;
        let (scheme, authority) = app_url.split_once("://").unwrap_or(("http", app_url));
        let authority = authority.split('/').next().unwrap_or_default();
        let (host, port) = match authority.rfind(':') {
            // A colon inside the brackets of an IPv6 address starts no port.
            Some(colon) if !authority[colon..].contains(']') => authority.split_at(colon),
            _ => (authority, ""),
        };
        let subdomain_of = if domain.contains('.') { "" } else { host };
        let dot = if subdomain_of.is_empty() { "" } else { "." };

        // The path of a URL starts at the first `/` after its host.
        let path = match location.split_once("://") {
            Some((_, rest)) => rest.find('/').map_or("", |start| &rest[start..]),
            None => location,
        };
        let slash = if path.is_empty() || path.starts_with('/') {
            ""
        } else {
            "/"
        };

        Some(format!(
            "{scheme}://{domain}{dot}{subdomain_of}{port}{slash}{path}"
        ))
    }
}

/// A tenant was [created](create). Its database exists and is migrated.
#[derive(Event)]
pub struct TenantCreated {
    /// The new tenant.
    pub tenant: Tenant,
}

/// A tenant's data or domains changed, through [`update`], [`add_domain`], or [`remove_domain`].
#[derive(Event)]
pub struct TenantUpdated {
    /// The tenant after the change.
    pub tenant: Tenant,
}

/// Work started to [run](crate::run) as the tenant with this ID. A listener runs as the tenant,
/// before the work. A listener that fails is reported, and the work still runs.
///
/// A `run` inside work that already runs as the same tenant dispatches no event. A tenant's
/// migrations run as the tenant, so a listener can run before the tenant's tables exist.
#[derive(Event)]
#[event(at_dispatch)]
pub struct TenantEntered {
    /// The ID of the tenant that the work runs as.
    pub id: TenantId,
}

/// Work that [ran](crate::run) as the tenant with this ID ended. A listener still runs as the
/// tenant. When the work panics or is dropped, such as a request that the client closes, the
/// listeners run in a task of their own.
#[derive(Event)]
#[event(at_dispatch)]
pub struct TenantLeft {
    /// The ID of the tenant that the work ran as.
    pub id: TenantId,
}

/// A tenant was [deleted](delete), with its database and its files.
#[derive(Event)]
pub struct TenantDeleted {
    /// The tenant before the delete.
    pub tenant: Tenant,
}

/// Returns the tenant that the current work [runs](crate::run) as.
///
/// ```no_run
/// # async fn example() -> laravel::Result<()> {
/// let tenant = laravel_tenantry::tenant().await?;
/// let name: Option<String> = tenant.get("name");
/// # Ok(())
/// # }
/// ```
///
/// A request that Tenantry identified already has its tenant. Other work reads the tenant from
/// the database once.
///
/// # Errors
///
/// Returns an error when no tenant is active, or when the tenant isn't in the `tenants` table.
pub async fn tenant() -> laravel::Result<Tenant> {
    match Scope::current() {
        Some(Scope::Tenant(_, Some(tenant))) => Ok(Tenant::clone(&tenant)),
        Some(Scope::Tenant(id, None)) => laravel::once_for(id, known).await,
        _ => Err(Error::NoTenant.into()),
    }
}

/// The tenant with the ID `id`, which must exist.
pub(crate) async fn known(id: TenantId) -> laravel::Result<Tenant> {
    match find(&id).await? {
        Some(tenant) => Ok(tenant),
        None => Err(Error::UnknownTenant { id }.into()),
    }
}

/// Returns every tenant, in the order of their IDs.
///
/// # Errors
///
/// Returns an error when the query fails.
pub async fn all() -> laravel::Result<Vec<Tenant>> {
    load(None).await
}

/// Returns the tenant with the ID `id`.
///
/// # Errors
///
/// Returns an error when the query fails.
pub async fn find(id: impl Into<TenantId>) -> laravel::Result<Option<Tenant>> {
    let id = id.into();
    Ok(load(Some(col("tenants.id").eq(id.as_str()))).await?.pop())
}

/// Returns the tenant with the ID `id`.
///
/// # Errors
///
/// Returns an error with the status 404 when no tenant has the ID, or an error when the query
/// fails.
pub async fn find_or_fail(id: impl Into<TenantId>) -> laravel::Result<Tenant> {
    known(id.into()).await
}

/// Returns the tenant whose [`domains`](Tenant::domains) hold `domain`. With
/// [`by::subdomain`](crate::by::subdomain), a tenant's domain is the label, such as `acme`.
///
/// # Errors
///
/// Returns an error when the query fails.
pub async fn for_domain(domain: &str) -> laravel::Result<Option<Tenant>> {
    for_host(&Host::of_request(domain)).await
}

/// The tenant whose domains hold `host`.
pub(crate) async fn for_host(host: &Host) -> laravel::Result<Option<Tenant>> {
    let served = db::table("domains")
        .select(["tenant_id"])
        .filter(col("domain").eq(host.as_str()));

    Ok(load(Some(col("tenants.id").is_in(served))).await?.pop())
}

#[derive(db::FromRow)]
struct Row {
    id: String,
    #[db(json)]
    data: Value,
    down: bool,
    domain: Option<String>,
}

/// Reads the tenants that match `filter`, each with its domains, in one query.
async fn load(filter: Option<Condition>) -> laravel::Result<Vec<Tenant>> {
    let rows = central(|| {
        db::table("tenants")
            .left_join("domains", col("domains.tenant_id").eq(col("tenants.id")))
            .select([
                "tenants.id",
                "tenants.data",
                "tenants.down",
                "domains.domain",
            ])
            .filter(db::all(filter))
            .order_by("tenants.id")
            .order_by("domains.id")
            .get::<Row>()
    })
    .await?;

    let mut tenants: Vec<Tenant> = Vec::new();
    for row in rows {
        if tenants.last().is_none_or(|tenant| tenant.id != *row.id) {
            tenants.push(Tenant {
                id: TenantId::new(&row.id)?,
                data: row.data,
                domains: Vec::new(),
                down: row.down,
            });
        }
        if let (Some(tenant), Some(domain)) = (tenants.last_mut(), row.domain) {
            tenant.domains.push(domain);
        }
    }

    Ok(tenants)
}

/// Creates a tenant: its row, its domains, and its migrated database.
///
/// The tenant gets a new UUID as its ID. [`Create::id`] gives it an ID that you choose.
///
/// ```no_run
/// # async fn example() -> laravel::Result<()> {
/// use laravel_tenantry::tenants;
/// use serde_json::json;
///
/// let acme = tenants::create()
///     .domain("acme.example.com")
///     .data(json!({ "name": "Acme" }))
///     .await?;
/// # Ok(())
/// # }
/// ```
///
/// Awaiting it dispatches [`TenantCreated`]. It returns an error when the ID can't be a tenant
/// ID, when the tenant or one of its domains exists, when a domain is a central domain or isn't
/// a host name, or when the database can't be built.
///
/// The database is built first, and the tenant's rows are written last. So a create that fails,
/// or that ends before its end, keeps no tenant, and no other work sees a tenant without its
/// tables. A create that fails also drops the database that it made, when the ID is a new UUID. Until then, the work that builds the tenant reads it with [`tenant`](crate::tenant()).
///
/// It also returns the error of a listener that fails. The tenant is kept then, because its
/// database exists.
pub fn create() -> Create {
    Create {
        id: None,
        domains: Vec::new(),
        data: Value::Object(serde_json::Map::new()),
    }
}

/// A tenant to create. See [`create`].
#[must_use = "a tenant is created when you await it"]
pub struct Create {
    id: Option<TenantId>,
    domains: Vec<String>,
    data: Value,
}

impl Create {
    /// Gives the tenant the ID `id` in place of a new UUID, such as the key of a team that the
    /// application already has.
    ///
    /// No other tenant has a new UUID, before or after. An ID that you choose can be the ID of a
    /// tenant that you deleted. The new tenant then gets what stays of the old one under that ID,
    /// such as values in a shared cache store.
    pub fn id(mut self, id: impl Into<TenantId>) -> Self {
        self.id = Some(id.into());
        self
    }

    /// Adds a domain that serves the tenant.
    pub fn domain(mut self, domain: impl AsRef<str>) -> Self {
        self.domains.push(domain.as_ref().to_owned());
        self
    }

    /// Sets what the application keeps about the tenant.
    pub fn data(mut self, data: Value) -> Self {
        self.data = data;
        self
    }

    async fn run(self) -> laravel::Result<Tenant> {
        let generated = self.id.is_none();
        let id = match self.id {
            Some(id) => id,
            None => TenantId::new(&str::uuid().to_string())?,
        };
        let domains = self
            .domains
            .iter()
            .map(|domain| served(domain).map(String::from));
        let tenant = Tenant {
            id: id.clone(),
            data: self.data,
            domains: domains.collect::<Result<_, _>>()?,
            down: false,
        };

        match database::connection(&id) {
            Some(connection) => {
                database::one_at_a_time(build(&id, &tenant, connection, generated)).await?;
            }
            None => write(&tenant).await?,
        }
        TenantCreated {
            tenant: tenant.clone(),
        }
        .dispatch()
        .await?;

        Ok(tenant)
    }
}

impl IntoFuture for Create {
    type Output = laravel::Result<Tenant>;
    type IntoFuture = Pin<Box<dyn Future<Output = Self::Output> + Send>>;

    fn into_future(self) -> Self::IntoFuture {
        Box::pin(self.run())
    }
}

/// Builds the database of `tenant`, then writes its rows. The rows come last, so no other work
/// sees the tenant before its tables exist, and a build that ends before its end keeps no tenant.
///
/// `generated` says that the ID is a new UUID. Then only this build can have made the database,
/// so a build that fails drops it. An ID that the application chose can be in another process's
/// build at the same moment, so that database stays.
async fn build(
    id: &TenantId,
    tenant: &Tenant,
    connection: String,
    generated: bool,
) -> laravel::Result<()> {
    central(|| free(tenant)).await?;
    let mut unbuilt = Unbuilt(Some(connection));
    let built = match database::prepare(id, Some(tenant)).await {
        Ok(_) => write(tenant).await,
        Err(error) => Err(error),
    };
    // Another process can create the same tenant at this moment. That tenant has the connection.
    let exists =
        |error: &laravel::Error| matches!(error.downcast_ref(), Some(Error::TenantExists { .. }));
    match &built {
        Err(error) if !exists(error) => {
            if generated {
                // The first error says why the build failed, so the build returns it. A drop that
                // fails too leaves the database, as a build with a chosen ID does.
                if let Err(error) = database::destroy(id, tenant).await {
                    laravel::report(error);
                }
            }
        }
        _ => unbuilt.0 = None,
    }

    built
}

/// Forgets the connection of a tenant that `create` builds, unless the tenant gets its rows.
/// Only a tenant in the `tenants` table has a connection.
struct Unbuilt(Option<String>);

impl Drop for Unbuilt {
    fn drop(&mut self) {
        if let Some(connection) = &self.0 {
            db::manager().remove_connection(connection);
        }
    }
}

/// Writes the rows of `tenant`. The keys of the tables refuse an ID or a domain in use.
async fn write(tenant: &Tenant) -> laravel::Result<()> {
    let written = central(|| {
        db::transaction(async |_| {
            // SQLite has no row lock. There, a transaction that reads before it writes fails when
            // another transaction writes. So this one writes first, and that locks the file.
            db::table("tenants")
                .insert(values! { id: tenant.id.as_str(), data: &tenant.data })
                .await?;
            let domains = tenant.domains.iter();
            let domains: Vec<_> = domains
                .map(|domain| values! { domain: domain, tenant_id: tenant.id.as_str() })
                .collect();
            if !domains.is_empty() {
                db::table("domains").insert(domains).await?;
            }
            Ok(())
        })
    })
    .await;

    if written.is_err() {
        // Names the ID or the domain in use, which another create can have written a moment ago.
        central(|| free(tenant)).await?;
    }
    written
}

/// Returns an error when the ID of `tenant`, or one of its domains, is in use.
async fn free(tenant: &Tenant) -> laravel::Result<()> {
    if db::table("tenants")
        .filter(col("id").eq(tenant.id.as_str()))
        .exists()
        .await?
    {
        return Err(Error::TenantExists {
            id: tenant.id.clone(),
        }
        .into());
    }
    let taken: Option<String> = db::table("domains")
        .filter(col("domain").is_in(tenant.domains.clone()))
        .value("domain")
        .await?;
    if let Some(domain) = taken {
        return Err(Error::DomainTaken { domain }.into());
    }

    Ok(())
}

/// Removes the rows of the tenant with the ID `id`, and returns whether the tenant had a row.
async fn remove(id: &TenantId) -> laravel::Result<bool> {
    db::transaction(async |_| {
        for table in ["domains", "tenant_impersonations"] {
            db::table(table)
                .filter(col("tenant_id").eq(id.as_str()))
                .delete()
                .await?;
        }
        let removed = db::table("tenants")
            .filter(col("id").eq(id.as_str()))
            .delete()
            .await?;
        Ok(removed > 0)
    })
    .await
}

/// Deletes the tenant with the ID `id`: its database, its directory on each disk, where
/// [`path`](crate::path) puts its files, its domains, and its row.
///
/// It takes the tenant [down](down) first, so no request writes to a tenant that loses its
/// database. The row goes last, so no new tenant gets the ID while the database or a file stays.
/// Then it dispatches [`TenantDeleted`].
///
/// In the `testing` environment, the database stays, because tests share it. The directory
/// doesn't stay, so a test that deletes a tenant needs a `storage::fake` of each disk.
///
/// The tenant's values in a cache store that the tenants share stay until they expire, because
/// the framework can't remove the values of one [`key`](crate::key) prefix.
///
/// # Errors
///
/// Returns an error when the tenant doesn't exist, when the database can't be dropped, or when a
/// disk can't delete the directory. The tenant stays then, down, and a second `delete` does the
/// rest. It also returns the error of a listener that fails, and the tenant is gone then.
pub async fn delete(id: impl Into<TenantId>) -> laravel::Result<()> {
    let id = id.into();
    let tenant = known(id.clone()).await?;

    down(&id).await?;
    database::destroy(&id, &tenant).await?;
    delete_files(&id).await?;
    // Another `delete` of the same tenant can remove the row first. It dispatches the event.
    if !central(|| remove(&id)).await? {
        return Err(Error::UnknownTenant { id: tenant.id }.into());
    }
    TenantDeleted { tenant }.dispatch().await
}

/// Deletes the directory of the tenant from each disk. A disk that fails doesn't keep the
/// directory on the other disks.
async fn delete_files(id: &TenantId) -> laravel::Result<()> {
    let directory = tenant::directory(id);
    let mut deleted = Ok(());
    for name in laravel::config().filesystems.disks.keys() {
        // Each application has an `s3` disk, which is invalid without a bucket. The application
        // can't write to a disk with an invalid configuration, so it holds no files.
        let Ok(disk) = storage::disk(name) else {
            continue;
        };
        deleted = deleted.and(disk.delete_directory(&directory).await);
    }

    deleted
}

/// Changes what the application keeps about the tenant with the ID `id`, and returns the tenant.
/// `change` gets the tenant's [`data`](Tenant::data).
///
/// ```no_run
/// # async fn example() -> laravel::Result<()> {
/// use laravel_tenantry::{TenantId, tenants};
/// use serde_json::json;
///
/// tenants::update("acme".parse::<TenantId>()?, |data| data["plan"] = json!("pro")).await?;
/// # Ok(())
/// # }
/// ```
///
/// The read and the write are one transaction that locks the tenant's row, so two changes at the
/// same time both stay. It dispatches [`TenantUpdated`].
///
/// # Errors
///
/// Returns an error when the tenant doesn't exist, or when a query fails. It also returns the
/// error of a listener that fails, and the change stays then. [`add_domain`] and
/// [`remove_domain`] do the same.
pub async fn update(
    id: impl Into<TenantId>,
    change: impl FnOnce(&mut Value) + Send,
) -> laravel::Result<Tenant> {
    #[derive(db::FromRow)]
    struct Stored {
        #[db(json)]
        data: Value,
    }

    let id = id.into();

    central(|| {
        db::transaction(async |_| {
            let tenant = || db::table("tenants").filter(col("id").eq(id.as_str()));
            // SQLite has no row lock. There, a transaction that reads before it writes fails when
            // another transaction writes. So this one writes first, and that locks the file.
            tenant().update(values! { id: id.as_str() }).await?;
            let stored = tenant().select(["data"]).lock_for_update();
            let Some(Stored { mut data }) = stored.get().await?.pop() else {
                return Err(Error::UnknownTenant { id: id.clone() }.into());
            };
            change(&mut data);
            tenant().update(values! { data: &data }).await?;
            Ok(())
        })
    })
    .await?;

    updated(id).await
}

/// Adds `domain` to the domains that serve the tenant with the ID `id`, and returns the tenant.
/// It dispatches [`TenantUpdated`].
///
/// # Errors
///
/// Returns an error when the tenant doesn't exist, when the domain already serves a tenant, when
/// the domain is a central domain or isn't a host name, or when the query fails.
pub async fn add_domain(
    id: impl Into<TenantId>,
    domain: impl AsRef<str>,
) -> laravel::Result<Tenant> {
    let id = id.into();
    let domain = served(domain.as_ref())?;
    known(id.clone()).await?;
    central(|| async {
        let domains = || db::table("domains");
        let taken = || Error::DomainTaken {
            domain: domain.as_str().to_owned(),
        };
        if domains()
            .filter(col("domain").eq(domain.as_str()))
            .exists()
            .await?
        {
            return Err(taken().into());
        }
        let added = domains().insert(values! { domain: domain.as_str(), tenant_id: id.as_str() });
        match added.await {
            // Another call can add the domain between the check and the insert.
            Err(error) if db::is_unique_violation(&error) => Err(taken().into()),
            added => added.map(drop),
        }
    })
    .await?;

    updated(id).await
}

/// Removes `domain` from the domains that serve the tenant with the ID `id`, and returns the
/// tenant. It dispatches [`TenantUpdated`]. A tenant can lose its last domain, because another
/// [resolver](crate::by) can still find it.
///
/// # Errors
///
/// Returns an error when the tenant doesn't exist, when the domain doesn't serve the tenant, or
/// when the query fails.
pub async fn remove_domain(
    id: impl Into<TenantId>,
    domain: impl AsRef<str>,
) -> laravel::Result<Tenant> {
    let id = id.into();
    let written = domain.as_ref();
    let domain = Host::of_request(written);
    known(id.clone()).await?;
    let removed = central(|| async {
        let remove = |domain: &str| {
            let serving = db::table("domains").filter(col("tenant_id").eq(id.as_str()));
            serving.filter(col("domain").eq(domain)).delete()
        };
        // A row from before Tenantry checked each domain holds the text as it was written. One
        // call removes one row, so such a row goes first.
        match remove(written).await? {
            0 => remove(domain.as_str()).await,
            removed => Ok(removed),
        }
    })
    .await?;
    if removed == 0 {
        return Err(Error::UnknownDomain {
            domain: domain.into(),
        }
        .into());
    }

    updated(id).await
}

/// Returns `domain` as the `domains` table holds a domain that serves a tenant. The domain must
/// be text that the host of a request can be. A central domain can't serve a tenant, because
/// identification gives it to the application itself.
fn served(domain: &str) -> Result<Host, Error> {
    let domain = Host::written(domain);
    if !domain.is_a_name() {
        return Err(Error::InvalidDomain {
            domain: domain.into(),
        });
    }
    if identify::central_domains().contains(&domain) {
        return Err(Error::CentralDomain {
            domain: domain.into(),
        });
    }

    Ok(domain)
}

/// Reads the tenant with the ID `id` after a change, and tells the application about it.
async fn updated(id: TenantId) -> laravel::Result<Tenant> {
    let tenant = known(id).await?;
    let event = TenantUpdated {
        tenant: tenant.clone(),
    };
    event.dispatch().await?;

    Ok(tenant)
}

/// Takes the tenant with the ID `id` down for maintenance. Each request for the tenant then gets a
/// 503, until [`up`] brings the tenant back. [`run`](crate::run) still works, so jobs and commands
/// still reach the tenant.
///
/// # Errors
///
/// Returns an error when the tenant doesn't exist, or when the query fails.
pub async fn down(id: impl Into<TenantId>) -> laravel::Result<()> {
    set_down(id.into(), true).await
}

/// Brings the tenant with the ID `id` back from [maintenance](down).
///
/// # Errors
///
/// Returns an error when the tenant doesn't exist, or when the query fails.
pub async fn up(id: impl Into<TenantId>) -> laravel::Result<()> {
    set_down(id.into(), false).await
}

async fn set_down(id: TenantId, down: bool) -> laravel::Result<()> {
    // MySQL counts no row for an update that changes nothing, so the count can't find the tenant.
    known(id.clone()).await?;
    central(|| {
        db::table("tenants")
            .filter(col("id").eq(id.as_str()))
            .update(values! { down: down })
    })
    .await?;
    Ok(())
}

/// Runs `work` as `tenant`, which the caller already read, so that [`tenant`] needs no query.
pub(crate) async fn run<T, F, W>(tenant: Tenant, work: F) -> laravel::Result<T>
where
    F: FnOnce() -> W,
    W: IntoFuture<Output = T>,
{
    let id = tenant.id.clone();

    Ok(tenant::run_as(id, Some(Arc::new(tenant)), work).await)
}
