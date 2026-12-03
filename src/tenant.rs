//! The tenant that the current work runs as.

use std::fmt;

use laravel::db::{self, Condition, IntoExpr};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;

use crate::{Error, database};

tokio::task_local! {
    static SCOPE: Scope;
}

#[derive(Clone)]
pub(crate) enum Scope {
    Tenant(Id),
    Central,
}

impl Scope {
    pub(crate) fn current() -> Option<Self> {
        SCOPE.try_with(Clone::clone).ok()
    }
}

#[derive(Clone)]
pub(crate) enum Id {
    Int(i64),
    Text(String),
}

impl Id {
    fn of(tenant: impl Serialize) -> Self {
        let id = match serde_json::to_value(tenant) {
            Ok(Value::String(text)) => Some(Self::Text(text)),
            Ok(Value::Number(number)) => number.as_i64().map(Self::Int),
            _ => None,
        };
        id.expect("a tenant ID must serialize to a string or an integer")
    }

    /// Reads an ID that was typed as text, such as a command's argument.
    pub(crate) fn parse(text: &str) -> Self {
        text.parse()
            .map_or_else(|_| Self::Text(text.to_owned()), Self::Int)
    }
}

impl fmt::Display for Id {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Int(id) => id.fmt(formatter),
            Self::Text(id) => id.fmt(formatter),
        }
    }
}

/// Runs `work` as the tenant with the ID `tenant`, such as the rest of a request.
///
/// Inside `work`, [`id`] returns the tenant's ID and [`scope`] filters on it. With a
/// [tenant database](crate::TenantryServiceProvider::tenant_database), the tenant's database is
/// also the default connection of `work`.
///
/// Only work awaited inside `work` runs as the tenant. A task spawned from `work` does not, so
/// call `run` again inside the task.
///
/// # Panics
///
/// Panics if `tenant` doesn't serialize to a string or an integer.
pub async fn run<T>(tenant: impl Serialize, work: impl IntoFuture<Output = T>) -> T {
    run_as(Id::of(tenant), work.into_future()).await
}

pub(crate) async fn run_as<T>(id: Id, work: impl Future<Output = T>) -> T {
    let connection = database::connect(&id);
    let work = SCOPE.scope(Scope::Tenant(id), work);
    match connection {
        Some(connection) => db::using_connection(connection, work).await,
        None => work.await,
    }
}

/// Runs `work` as no tenant, for work that spans tenants, such as a report across all of them.
///
/// Inside `work`, queries on [tenant tables](crate::TenantryServiceProvider::tenant_table) need no
/// tenant, [`scope`] doesn't filter, and the default connection is the application's own again.
///
/// Only work awaited inside `work` runs this way. A task spawned from `work` does not.
pub async fn central<T>(work: impl IntoFuture<Output = T>) -> T {
    let work = SCOPE.scope(Scope::Central, work.into_future());
    match database::central() {
        Some(connection) => db::using_connection(connection, work).await,
        None => work.await,
    }
}

/// Returns the ID of the tenant the current work [runs](run) as.
///
/// ```no_run
/// # fn example() -> laravel::Result<()> {
/// let tenant: i64 = laravel_tenantry::id()?;
/// # Ok(())
/// # }
/// ```
///
/// # Errors
///
/// Returns an error when no tenant is active, or when the ID isn't a `T`.
pub fn id<T: DeserializeOwned>() -> laravel::Result<T> {
    let Some(Scope::Tenant(id)) = Scope::current() else {
        return Err(Error::NoTenant.into());
    };
    let value = match &id {
        Id::Int(id) => Value::from(*id),
        Id::Text(id) => Value::from(id.as_str()),
    };
    serde_json::from_value(value).map_err(|source| {
        Error::MismatchedId {
            id: id.to_string(),
            source,
        }
        .into()
    })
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
        Some(Scope::Tenant(Id::Int(id))) => column.into_expr().eq(id),
        Some(Scope::Tenant(Id::Text(id))) => column.into_expr().eq(id),
        Some(Scope::Central) => db::all(None::<Condition>),
        None => db::any(None::<Condition>),
    }
}
