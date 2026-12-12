//! Tenant models: the models of tenant tables, which `#[tenant_model]` marks.

use std::marker::PhantomData;
use std::ops::BitAnd;
use std::str::FromStr;

use laravel::db::{Builder, Condition, IntoCondition, IntoExpr};
use laravel::model::{Column, Draft, Hooks, Model};
pub use laravel_tenantry_macros::{hooks, tenant_model};

use crate::tenant;

/// The model of a tenant table, whose rows belong to a tenant through its tenant column.
///
/// `#[laravel_tenantry::tenant_model]` implements it. The attribute goes above `#[model]`:
///
/// ```no_run
/// use laravel::model::{create, model};
/// use laravel_tenantry::TenantModel;
///
/// #[laravel_tenantry::tenant_model]
/// #[model]
/// pub struct Project {
///     pub id: i64,
///     pub tenant_id: i64,
///     pub name: String,
/// }
///
/// # async fn example() -> laravel::Result<()> {
/// laravel_tenantry::run(2, || async {
///     let delta = create!(Project { name: "Delta" }).await?;
///     assert_eq!(delta.tenant_id, 2);
///     Project::ours().order_by(Project::name).get().await
/// })
/// .await?;
/// # Ok(())
/// # }
/// ```
///
/// The tenant column is `tenant_id`. `#[laravel_tenantry::tenant_model(column = team_id)]` names
/// another field.
///
/// A model without `#[model(hooks)]` gets `hooks`, and a `creating` hook that sets the tenant
/// column to the current tenant's ID. A value for the tenant column in the create's input doesn't
/// override it. In [`central`](crate::central), and outside a tenant, the create fails with
/// [`Error::NoTenant`](crate::Error::NoTenant).
///
/// The attribute goes above `#[model]`. Below it, the model doesn't compile:
///
/// ```compile_fail
/// use laravel::model::model;
///
/// #[model]
/// #[laravel_tenantry::tenant_model]
/// pub struct Project {
///     pub id: i64,
///     pub tenant_id: i64,
/// }
/// ```
#[diagnostic::on_unimplemented(
    message = "`{Self}` isn't a tenant model",
    label = "expected a tenant model",
    note = "put `#[laravel_tenantry::tenant_model]` above `#[model]` on `{Self}`"
)]
pub trait TenantModel: Model + TenantHooks {
    /// The type of the tenant column, such as `i64`.
    type Value: FromStr + IntoExpr + Clone + Send + Sync + 'static;

    /// The tenant column, such as `Project::tenant_id`.
    const COLUMN: Column<Self, Self::Value>;

    /// Returns the model's query, with the condition of the current tenant. Each call reads the
    /// tenant again, so build the query inside [`run`](crate::run).
    ///
    /// In [`central`](crate::central), the query reads every row. Outside both, the guard stops
    /// it.
    fn ours() -> Builder<Self>;

    /// Returns the condition that a row belongs to the current tenant, as
    /// [`scope`](crate::scope) of the tenant column does. Pass it to `filter`, or to a
    /// relationship's `filter` option:
    ///
    /// ```no_run
    /// use laravel::model::{HasMany, model};
    /// use laravel_tenantry::TenantModel;
    ///
    /// #[model]
    /// pub struct User {
    ///     pub id: i64,
    ///     #[has_many(filter = Project::scope())]
    ///     pub projects: HasMany<Project>,
    /// }
    ///
    /// #[laravel_tenantry::tenant_model]
    /// #[model]
    /// pub struct Project {
    ///     pub id: i64,
    ///     pub tenant_id: i64,
    ///     pub user_id: i64,
    /// }
    /// ```
    ///
    /// In [`central`](crate::central) work, the condition matches every row. Outside both, it
    /// matches no row.
    fn scope() -> TenantScope<Self> {
        TenantScope {
            condition: tenant::scope(Self::COLUMN),
            model: PhantomData,
        }
    }

    /// Sets the tenant column of a new model to the current tenant's ID. The `creating` hook of a
    /// tenant model calls it.
    ///
    /// # Errors
    ///
    /// Returns [`Error::NoTenant`](crate::Error::NoTenant) outside [`run`](crate::run), and
    /// [`Error::MismatchedId`](crate::Error::MismatchedId) when the tenant's ID isn't a
    /// [`Value`](Self::Value).
    fn set_tenant(draft: &mut Draft<Self>) -> laravel::Result<()> {
        draft.set(Self::COLUMN, tenant::id()?);
        Ok(())
    }
}

/// A tenant model whose `creating` hook sets its tenant column.
///
/// `#[laravel_tenantry::tenant_model]` implements it with the hook that it writes. A model with
/// `#[model(hooks)]` keeps its own `impl Hooks`, and marks it with `#[laravel_tenantry::hooks]`,
/// which implements it. Its `creating` then sets the tenant column first:
///
/// ```no_run
/// use laravel::model::{Draft, Hooks, model};
///
/// #[laravel_tenantry::tenant_model]
/// #[model(hooks)]
/// pub struct Project {
///     pub id: i64,
///     pub tenant_id: i64,
///     pub name: String,
/// }
///
/// #[laravel_tenantry::hooks]
/// impl Hooks for Project {
///     async fn creating(project: &mut Draft<Self>) -> laravel::Result<()> {
///         let name = project.get(Project::name).map(|name| name.trim().to_owned());
///         project.set(Project::name, name.unwrap_or_default());
///         Ok(())
///     }
/// }
/// ```
///
/// Without the mark, the model doesn't compile:
///
/// ```compile_fail,E0277
/// use laravel::model::{Draft, Hooks, model};
///
/// #[laravel_tenantry::tenant_model]
/// #[model(hooks)]
/// pub struct Project {
///     pub id: i64,
///     pub tenant_id: i64,
///     pub name: String,
/// }
///
/// impl Hooks for Project {
///     async fn creating(project: &mut Draft<Self>) -> laravel::Result<()> {
///         let name = project.get(Project::name).map(|name| name.trim().to_owned());
///         project.set(Project::name, name.unwrap_or_default());
///         Ok(())
///     }
/// }
/// ```
#[diagnostic::on_unimplemented(
    message = "the `impl Hooks for {Self}` has no `#[laravel_tenantry::hooks]`, so its `creating` doesn't set the tenant",
    label = "a tenant model with `#[model(hooks)]`",
    note = "put `#[laravel_tenantry::hooks]` above `impl Hooks for {Self}`"
)]
pub trait TenantHooks: Hooks {}

/// The condition that a row of the tenant model `M` belongs to the current tenant, which
/// [`TenantModel::scope`] returns. `filter` takes it, and so does a relationship's `filter`
/// option.
///
/// A tenant model's relationship to another tenant model takes it as its filter. `&` adds a
/// condition, and keeps the type:
///
/// ```no_run
/// use laravel::model::{BelongsTo, HasMany, model};
/// use laravel_tenantry::TenantModel;
///
/// #[laravel_tenantry::tenant_model]
/// #[model]
/// pub struct Project {
///     pub id: i64,
///     pub tenant_id: i64,
///     pub user_id: i64,
///     #[has_many(filter = Task::scope())]
///     pub tasks: HasMany<Task>,
///     #[has_many(filter = Task::scope() & Task::name.ne("Done"))]
///     pub open_tasks: HasMany<Task>,
///     #[belongs_to]
///     pub user: BelongsTo<User>,
/// }
///
/// #[laravel_tenantry::tenant_model]
/// #[model]
/// pub struct Task {
///     pub id: i64,
///     pub tenant_id: i64,
///     pub project_id: i64,
///     pub name: String,
/// }
///
/// #[model]
/// pub struct User {
///     pub id: i64,
/// }
/// ```
///
/// `User` isn't a tenant model, so its relationship needs no filter. A relationship to a tenant
/// model without the filter doesn't compile:
///
/// ```compile_fail,E0277
/// use laravel::model::{HasMany, model};
///
/// #[laravel_tenantry::tenant_model]
/// #[model]
/// pub struct Project {
///     pub id: i64,
///     pub tenant_id: i64,
///     #[has_many]
///     pub tasks: HasMany<Task>,
/// }
///
/// #[laravel_tenantry::tenant_model]
/// #[model]
/// pub struct Task {
///     pub id: i64,
///     pub tenant_id: i64,
///     pub project_id: i64,
/// }
/// ```
///
/// Nor does a filter of another type, such as a condition without the tenant:
///
/// ```compile_fail,E0277
/// use laravel::model::{HasMany, model};
///
/// #[laravel_tenantry::tenant_model]
/// #[model]
/// pub struct Project {
///     pub id: i64,
///     pub tenant_id: i64,
///     #[has_many(filter = Task::name.ne("Done"))]
///     pub tasks: HasMany<Task>,
/// }
///
/// #[laravel_tenantry::tenant_model]
/// #[model]
/// pub struct Task {
///     pub id: i64,
///     pub tenant_id: i64,
///     pub project_id: i64,
///     pub name: String,
/// }
/// ```
///
/// The check covers `has_one`, `has_many`, `belongs_to`, `belongs_to_many`, `morph_one`,
/// `morph_many`, `morph_to_many`, and `morphed_by_many`. A through relationship reads the tenant
/// model's rows through the intermediate model's relationship, which that model's attribute
/// checks. The guard checks a `morph_to`, and each relationship of a model that isn't a tenant
/// model, when it runs.
#[must_use]
pub struct TenantScope<M> {
    condition: Condition,
    model: PhantomData<fn() -> M>,
}

impl<M> IntoCondition for TenantScope<M> {
    fn into_condition(self) -> Option<Condition> {
        Some(self.condition)
    }
}

/// Adds a condition to the tenant's condition, as in
/// `filter = Task::scope() & Task::name.ne("Done")`. The result is still the condition of the
/// tenant model `M`, so a relationship of a tenant model takes it.
impl<M, C: Into<Condition>> BitAnd<C> for TenantScope<M> {
    type Output = Self;

    fn bitand(self, condition: C) -> Self {
        Self {
            condition: self.condition & condition,
            model: PhantomData,
        }
    }
}
