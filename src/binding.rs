//! Route model binding of tenant models.

use std::ops::{Deref, DerefMut};

use laravel::axum::extract::FromRequestParts;
use laravel::axum::http::request::Parts;
use laravel::db::{IntoExpr, col};
use laravel::routing::{Bound, RouteModel};

use crate::model::TenantModel;
use crate::tenant;

/// A tenant model that a route parameter names, found among the rows of the current tenant.
///
/// A handler takes it as an argument, in place of the model:
///
/// ```no_run
/// use laravel::model::model;
/// use laravel::routing::Router;
/// use laravel_tenantry::Ours;
///
/// #[laravel_tenantry::tenant_model]
/// #[model]
/// pub struct Project {
///     pub id: i64,
///     pub tenant_id: i64,
///     pub name: String,
/// }
///
/// // GET /projects/{project}
/// async fn show(project: Ours<Project>) -> String {
///     project.name.clone()
/// }
///
/// fn routes(route: &mut Router) {
///     route.get("/projects/{project}", show);
/// }
/// ```
///
/// It finds the model by the model's route key, through [`TenantModel::ours`]. A key of another
/// tenant's model gets a 404, and so does a key that names no model. In
/// [`central`](crate::central), and outside a tenant, the request fails with
/// [`Error::NoTenant`](crate::Error::NoTenant). So put [`require_tenant`](crate::require_tenant)
/// on its routes.
///
/// It dereferences to the model, and [`into_inner`](Self::into_inner) takes the model out.
/// `Request::model` finds it too, by the parameter's name. A request finds it once, and shares
/// it. In [`run`](crate::run) of another tenant, `Request::model` still gives that one.
///
/// It finds the model by its own parameter alone:
///
/// - A parameter that names a field, as `{project:slug}` does, fails the request with a 500.
/// - With `scope_bindings`, it doesn't check the parameter before it. Take the model itself
///   there, under a parent whose relationship has `filter = Project::scope()`.
#[derive(Clone, Debug)]
pub struct Ours<M>(M);

impl<M> Ours<M> {
    /// Returns the model.
    pub fn into_inner(self) -> M {
        self.0
    }
}

impl<M> Deref for Ours<M> {
    type Target = M;

    fn deref(&self) -> &M {
        &self.0
    }
}

impl<M> DerefMut for Ours<M> {
    fn deref_mut(&mut self) -> &mut M {
        &mut self.0
    }
}

impl<M> RouteModel for Ours<M>
where
    M: TenantModel + RouteModel,
    <M as RouteModel>::Key: IntoExpr,
{
    const PARAMETER: &'static str = M::PARAMETER;

    type Key = <M as RouteModel>::Key;

    async fn find(key: Self::Key) -> laravel::Result<Option<Self>> {
        tenant::current()?;
        let route_key = col(format!("{}.{}", M::META.table, M::META.route_key));
        let found = M::ours().filter(route_key.eq(key)).first().await?;
        Ok(found.map(Ours))
    }
}

impl<M, S> FromRequestParts<S> for Ours<M>
where
    M: TenantModel + RouteModel,
    <M as RouteModel>::Key: IntoExpr,
    S: Send + Sync,
{
    type Rejection = laravel::Error;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> laravel::Result<Self> {
        let Bound(ours) = Bound::<Self>::from_request_parts(parts, state).await?;
        Ok(ours)
    }
}
