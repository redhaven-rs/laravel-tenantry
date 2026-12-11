//! The tenant that the current work runs as.

use std::fmt;
use std::str::FromStr;
use std::sync::Arc;

use laravel::context::Context;
use laravel::db::{self, Condition, IntoExpr};
use laravel::event;
use laravel::queue::{Next, middleware};
use laravel::task;
use serde::de::{self, Deserialize, Deserializer};
use serde::{Serialize, Serializer};

use crate::registry::{self, Tenant, TenantEntered, TenantLeft};
use crate::{Error, database};

tokio::task_local! {
    static SCOPE: Scope;
}

#[derive(Clone)]
pub(crate) enum Scope {
    /// The tenant, with its row when the code that entered the tenant had it.
    Tenant(TenantId, Option<Arc<Tenant>>),
    Central,
}

impl Scope {
    pub(crate) fn current() -> Option<Self> {
        SCOPE.try_with(Clone::clone).ok()
    }
}

/// A tenant's ID: 1 to 63 letters, digits, `-`, or `_`. It is text that can name a database, so
/// `007` and `7` are two tenants.
///
/// Each function that takes a tenant's ID takes a `TenantId` or an integer. Text becomes a
/// `TenantId` with `parse`, which checks it once:
///
/// ```no_run
/// # use laravel::model::model;
/// # #[model]
/// # pub struct Note { pub id: i64 }
/// # async fn example() -> laravel::Result<()> {
/// use laravel_tenantry::TenantId;
///
/// let acme: TenantId = "acme".parse()?;
/// let notes = laravel_tenantry::run(acme, || Note::query().count()).await?;
/// let first = laravel_tenantry::run(1, || Note::query().count()).await?;
/// # Ok(())
/// # }
/// ```
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct TenantId(Arc<str>);

impl TenantId {
    const MAX_LENGTH: usize = 63;

    /// Returns `text` as a tenant's ID.
    ///
    /// # Errors
    ///
    /// Returns [`Error::InvalidId`] when `text` isn't 1 to 63 letters, digits, `-`, or `_`.
    pub fn new(text: &str) -> Result<Self, Error> {
        let names_a_database =
            |byte: u8| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_';
        if text.is_empty() || text.len() > Self::MAX_LENGTH || !text.bytes().all(names_a_database) {
            return Err(Error::InvalidId);
        }

        Ok(Self(text.into()))
    }

    /// Returns the ID as text.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The ID as a number, when it is how that number is written. `scope` then compares a
    /// numeric `tenant_id` column with a number.
    fn as_number(&self) -> Option<i64> {
        let number: i64 = self.0.parse().ok()?;
        (number.to_string() == *self.0).then_some(number)
    }
}

impl fmt::Display for TenantId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(formatter)
    }
}

impl AsRef<str> for TenantId {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl PartialEq<str> for TenantId {
    fn eq(&self, other: &str) -> bool {
        *self.0 == *other
    }
}

impl PartialEq<&str> for TenantId {
    fn eq(&self, other: &&str) -> bool {
        *self.0 == **other
    }
}

impl FromStr for TenantId {
    type Err = Error;

    fn from_str(text: &str) -> Result<Self, Error> {
        Self::new(text)
    }
}

impl TryFrom<&str> for TenantId {
    type Error = Error;

    fn try_from(text: &str) -> Result<Self, Error> {
        Self::new(text)
    }
}

impl TryFrom<String> for TenantId {
    type Error = Error;

    fn try_from(text: String) -> Result<Self, Error> {
        Self::new(&text)
    }
}

impl From<&Self> for TenantId {
    fn from(id: &Self) -> Self {
        id.clone()
    }
}

/// An integer is digits with at most a `-` in front, so each one is a tenant's ID.
macro_rules! from_integers {
    ($($integer:ty),*) => {$(
        impl From<$integer> for TenantId {
            fn from(number: $integer) -> Self {
                Self(number.to_string().into())
            }
        }
    )*};
}

from_integers!(
    i8, i16, i32, i64, i128, isize, u8, u16, u32, u64, u128, usize
);

impl Serialize for TenantId {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.0)
    }
}

impl<'de> Deserialize<'de> for TenantId {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        Self::new(&text).map_err(de::Error::custom)
    }
}

/// Runs `work` as the tenant with the ID `tenant`, such as the rest of a request.
///
/// ```no_run
/// # use laravel::model::model;
/// # #[model]
/// # pub struct Note { pub id: i64 }
/// # async fn example() -> laravel::Result<()> {
/// let acme: laravel_tenantry::TenantId = "acme".parse()?;
/// let notes = laravel_tenantry::run(acme, || Note::query().count()).await?;
/// # Ok(())
/// # }
/// ```
///
/// Inside `work`, [`id`] returns the tenant's ID and [`scope`] filters on it. With a
/// [tenant database](crate::TenantryServiceProvider::tenant_database), the tenant's database is
/// also the default connection of `work`.
///
/// `work` is a closure, because a query picks its connection when it is built. The closure runs
/// as the tenant, so what it builds belongs to the tenant.
///
/// Only work awaited inside `work` runs as the tenant. A task spawned from `work` does not, so
/// spawn it with [`spawn`].
pub async fn run<T, F, W>(tenant: impl Into<TenantId>, work: F) -> T
where
    F: FnOnce() -> W,
    W: IntoFuture<Output = T>,
{
    run_as(tenant.into(), None, work).await
}

pub(crate) async fn run_as<T, F, W>(id: TenantId, mut tenant: Option<Arc<Tenant>>, work: F) -> T
where
    F: FnOnce() -> W,
    W: IntoFuture<Output = T>,
{
    let connection = database::connection(&id);
    if let Some(connection) = &connection
        && !database::is_registered(connection)
    {
        // Only a tenant in the `tenants` table gets a connection, so an ID that names no tenant
        // leaves nothing behind.
        let registered = async {
            if tenant.is_none() {
                tenant = Some(Arc::new(registry::known(id.clone()).await?));
            }
            database::register(&id, tenant.as_deref()).await
        };
        if let Err(error) = Box::pin(registered).await {
            // The work still runs on the tenant's connection. Without a registration, each of
            // its queries fails, and none reaches another database.
            laravel::report(error);
        }
    }

    // Work that already runs as this tenant enters no tenant, so it dispatches no event. It
    // keeps the tenant's row, when the outer work has it.
    if let Some(Scope::Tenant(current, row)) = Scope::current()
        && current == id
    {
        return enter(Scope::Tenant(id, tenant.or(row)), connection, work).await;
    }
    let scope = Scope::Tenant(id.clone(), tenant);

    enter(scope, connection, || async move {
        let mut leaving = Leaving(Some(id.clone()));
        announce(TenantEntered { id }).await;
        let output = work().await;
        if let Some(id) = leaving.0.take() {
            announce(TenantLeft { id }).await;
        }
        output
    })
    .await
}

/// Dispatches [`TenantLeft`] for work that ends before its end: a panic, or a request that the
/// client closes. Nothing can await in a drop, so the listeners run in a task of their own.
struct Leaving(Option<TenantId>);

impl Drop for Leaving {
    #[expect(
        clippy::disallowed_methods,
        reason = "each task enters the tenant itself, through `enter`"
    )]
    fn drop(&mut self) {
        let in_the_application =
            Context::current().is_some() && tokio::runtime::Handle::try_current().is_ok();
        let (Some(id), Some(scope), true) = (self.0.take(), Scope::current(), in_the_application)
        else {
            return;
        };
        let connection = database::connection(&id);
        let left = move || enter(scope, connection, || announce(TenantLeft { id }));

        // A graceful shutdown waits for background work. It admits none after it starts, so the
        // listeners then run in a plain task.
        let waited_for = {
            let left = left.clone();
            task::background(async move {
                left().await;
                Ok(())
            })
        };
        if waited_for.is_err() {
            task::spawn(left());
        }
    }
}

/// Dispatches `event`. A listener that fails is reported, and the tenant's work goes on. Work
/// outside the application, such as a task from `tokio::spawn`, has no listeners.
async fn announce<E: Send + Sync + 'static>(event: E) {
    if Context::current().is_none() {
        return;
    }
    if let Err(error) = Box::pin(event::dispatch(event)).await {
        laravel::report(error);
    }
}

/// Runs `work` as no tenant, for work that spans tenants, such as a report across all of them.
///
/// Inside `work`, queries on [tenant tables](crate::TenantryServiceProvider::tenant_table) need no
/// tenant, [`scope`] doesn't filter, and the default connection is the application's own again.
///
/// Only work awaited inside `work` runs this way. A task spawned from `work` does not, so spawn
/// it with [`spawn`].
pub async fn central<T, F, W>(work: F) -> T
where
    F: FnOnce() -> W,
    W: IntoFuture<Output = T>,
{
    enter(Scope::Central, database::central_connection(), work).await
}

/// Runs `work` in `scope`, with `connection` as the default connection.
async fn enter<T, F, W>(scope: Scope, connection: Option<String>, work: F) -> T
where
    F: FnOnce() -> W,
    W: IntoFuture<Output = T>,
{
    let work = SCOPE.scope(scope, async move { work().await });

    // Each scope keeps a copy of the future that it wraps, so the stack of a caller would grow
    // with every nested `run`. The box keeps that growth on the heap.
    match connection {
        Some(connection) => Box::pin(db::using_connection(connection, work)).await,
        None => Box::pin(work).await,
    }
}

/// Spawns `work` as a task that runs as the same tenant, or in the same [`central`] work, as the
/// code that calls it. [`laravel::task::spawn`] alone keeps the database connection, but not the
/// tenant.
#[expect(
    clippy::disallowed_methods,
    reason = "this is the spawn that carries the tenant"
)]
pub fn spawn<F>(work: F) -> tokio::task::JoinHandle<F::Output>
where
    F: Future + Send + 'static,
    F::Output: Send + 'static,
{
    match Scope::current() {
        Some(scope) => laravel::task::spawn(SCOPE.scope(scope, work)),
        None => laravel::task::spawn(work),
    }
}

/// Job middleware that runs a job as the tenant with the ID `tenant`. A worker runs each job with
/// no tenant, so the job carries the ID of its tenant and names this middleware:
///
/// ```no_run
/// use laravel::queue::{IntoMiddleware, Queueable, job};
///
/// #[derive(Queueable)]
/// pub struct SendInvoice {
///     pub tenant_id: laravel_tenantry::TenantId,
///     pub invoice_id: i64,
/// }
///
/// #[job]
/// impl SendInvoice {
///     fn middleware(&self) -> impl IntoMiddleware {
///         laravel_tenantry::in_tenant(self.tenant_id.clone())
///     }
///
///     async fn handle(self) -> laravel::Result<()> {
///         // This code runs as the tenant...
///         Ok(())
///     }
/// }
/// ```
///
/// Dispatch the job with `tenant_id: laravel_tenantry::id()?`. A model in a field of the job is
/// read before the middleware runs, so carry the ID of a tenant's model, not the model.
#[middleware]
pub async fn in_tenant(next: Next, tenant: TenantId) -> laravel::Result<()> {
    run_as(tenant, None, || next.run()).await
}

/// Returns `name` as a key of the current tenant, such as `tenant:acme:settings`, for a store
/// that the tenants share: the cache, a lock, or a rate limiter. The framework has no cache
/// prefix for each tenant, so each key needs this call.
///
/// ```no_run
/// # async fn example() -> laravel::Result<()> {
/// use laravel::cache;
/// use laravel_tenantry::key;
///
/// let settings: Option<String> = cache::get(&key("settings")).await?;
/// # Ok(())
/// # }
/// ```
///
/// Outside a tenant, it returns `name`. A tenant's key starts with `tenant:`, so keep that
/// prefix out of the names of the central application.
#[must_use]
pub fn key(name: impl AsRef<str>) -> String {
    match current() {
        Ok(id) => format!("tenant:{id}:{}", name.as_ref()),
        Err(_) => name.as_ref().to_owned(),
    }
}

/// Returns `path` in the directory of the current tenant, such as `tenants/acme/photos`, for a
/// disk that the tenants share. The framework has no disk root for each tenant, so each path
/// needs this call.
///
/// ```no_run
/// # async fn example(photo: laravel::http::UploadedFile) -> laravel::Result<()> {
/// let stored = photo.store(&laravel_tenantry::path("photos")).await?;
/// # Ok(())
/// # }
/// ```
///
/// Outside a tenant, it returns `path`. [`tenants::delete`](crate::tenants::delete) deletes the
/// tenant's directory from each disk.
#[must_use]
pub fn path(path: impl AsRef<str>) -> String {
    let path = path.as_ref();
    match current() {
        Ok(id) => format!("{}/{}", directory(&id), path.trim_start_matches('/')),
        Err(_) => path.to_owned(),
    }
}

/// The directory that holds the files of the tenant with the ID `id`, on each disk.
pub(crate) fn directory(id: &TenantId) -> String {
    format!("tenants/{id}")
}

/// Returns `name` as a broadcast channel of the current tenant, such as `tenants.acme.orders.5`.
/// One broadcast server carries the channels of every tenant, so each channel of a tenant needs
/// this call, or a `tenants.{tenant_id}.` prefix in the event's `broadcast` attribute.
///
/// ```no_run
/// # async fn example(export_id: i64) -> laravel::Result<()> {
/// use laravel::broadcast;
/// use laravel_tenantry::channel;
/// use serde_json::json;
///
/// broadcast::private(channel(format!("exports.{export_id}")))
///     .send("export.progress", json!({ "percent": 75 }))
///     .await?;
/// # Ok(())
/// # }
/// ```
///
/// Register the channel as `tenants.{tenant}.exports.{export}`, and check the tenant with [`is`]
/// in its callback. Outside a tenant, it returns `name`.
#[must_use]
pub fn channel(name: impl AsRef<str>) -> String {
    match current() {
        Ok(id) => format!("tenants.{id}.{}", name.as_ref()),
        Err(_) => name.as_ref().to_owned(),
    }
}

/// Returns whether the current work runs as the tenant with the ID `tenant`. Use it to check a
/// tenant ID that the client sent, such as the `{tenant}` of a broadcast channel.
///
/// ```no_run
/// # use laravel::routing::Params;
/// async fn exports(Params((tenant, _export)): Params<(String, i64)>) -> bool {
///     laravel_tenantry::is(&tenant)
/// }
/// ```
#[must_use]
#[expect(
    clippy::needless_pass_by_value,
    reason = "the public API takes a tenant ID by value, as `run` does"
)]
pub fn is(tenant: impl ToString) -> bool {
    current().is_ok_and(|id| id.as_str() == tenant.to_string())
}

/// Returns the ID of the tenant the current work [runs](run) as.
///
/// ```no_run
/// # fn example() -> laravel::Result<()> {
/// let tenant: laravel_tenantry::TenantId = laravel_tenantry::id()?;
/// # Ok(())
/// # }
/// ```
///
/// # Errors
///
/// Returns an error when no tenant is active, or when the ID isn't a `T`.
pub fn id<T: FromStr>() -> laravel::Result<T> {
    let id = current()?;

    id.as_str()
        .parse()
        .map_err(|_| Error::MismatchedId { id }.into())
}

/// The tenant that the current work runs as.
pub(crate) fn current() -> Result<TenantId, Error> {
    match Scope::current() {
        Some(Scope::Tenant(id, _)) => Ok(id),
        _ => Err(Error::NoTenant),
    }
}

/// Returns the condition that `column` holds the ID of the current tenant.
///
/// Pass it to `filter`, or to a relationship's `filter` option:
///
/// ```no_run
/// # use laravel::model::model;
/// # #[model]
/// # pub struct Project { pub id: i64, pub tenant_id: i64 }
/// # async fn example() -> laravel::Result<()> {
/// let projects = Project::query()
///     .filter(laravel_tenantry::scope(Project::tenant_id))
///     .get()
///     .await?;
/// # Ok(())
/// # }
/// ```
///
/// In [`central`] work, the condition matches every row. Outside both, it matches no row.
pub fn scope(column: impl IntoExpr) -> Condition {
    match Scope::current() {
        Some(Scope::Tenant(id, _)) => match id.as_number() {
            Some(number) => column.into_expr().eq(number),
            None => column.into_expr().eq(id.to_string()),
        },
        Some(Scope::Central) => db::all(None::<Condition>),
        None => db::any(None::<Condition>),
    }
}
