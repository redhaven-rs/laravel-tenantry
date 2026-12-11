//! Lets a user of the central application log in as a user of a tenant, without that user's
//! password. The central application makes a token, and sends its user to the tenant with it. The
//! tenant trades the token for the user to log in.
//!
//! A token works once, for 60 seconds, and only on the tenant that it was made for. It lives in
//! the `tenant_impersonations` table of the application's own database.
//!
//! ```no_run
//! # use laravel::auth::Auth;
//! # use laravel::http::Redirect;
//! # use laravel::routing::Params;
//! # use laravel::auth::{Authenticatable, RememberToken};
//! # use laravel::hash::PasswordHash;
//! # use laravel::model::model;
//! # #[model]
//! # #[derive(Authenticatable)]
//! # pub struct User {
//! #     pub id: i64,
//! #     pub email: String,
//! #     #[serde(skip)]
//! #     pub password: PasswordHash,
//! #     #[serde(skip)]
//! #     pub remember_token: Option<RememberToken>,
//! # }
//! use laravel_tenantry::{TenantId, impersonation, tenants};
//!
//! /// On the central application: send the admin to the tenant, as the user.
//! pub async fn store(Params((tenant, user_id)): Params<(String, i64)>) -> laravel::Result<Redirect> {
//!     let tenant: TenantId = tenant.parse()?;
//!     let token = impersonation::start(&tenant, user_id, "/dashboard").await?;
//!     let tenant = tenants::find_or_fail(tenant).await?;
//!
//!     Ok(Redirect::to(tenant.url(&format!("/impersonate/{token}")).unwrap_or_default()))
//! }
//!
//! /// On the tenant: log the user in.
//! pub async fn show(Params(token): Params<String>, auth: Auth<User>) -> laravel::Result<Redirect> {
//!     let impersonation = impersonation::finish(&token).await?;
//!     let user = User::find_or_fail(impersonation.user_id.parse::<i64>()?).await?;
//!     auth.login(&user).await?;
//!
//!     Ok(Redirect::to(impersonation.redirect))
//! }
//! ```
//!
//! Tenantry doesn't check who may impersonate. Protect the route that calls [`start`].

use laravel::db::{self, col, values};
use laravel::str;
use laravel::time::{Dates, ToSpan};

use crate::{Error, TenantId, central, registry, tenant};

/// What a token from [`start`] stands for.
#[derive(Clone, Debug, PartialEq, Eq, db::FromRow)]
pub struct Impersonation {
    /// The ID of the user to log in, as text.
    pub user_id: String,
    /// Where to send the user after the login.
    pub redirect: String,
}

/// Makes a token that lets its holder log in to the tenant with the ID `tenant` as the user with
/// the ID `user_id`, and then go to `redirect`. Give the token to a route of the tenant that
/// calls [`finish`].
///
/// # Errors
///
/// Returns an error when the tenant doesn't exist, or when a query fails.
pub async fn start(
    tenant: impl Into<TenantId>,
    user_id: impl ToString,
    redirect: impl Into<String>,
) -> laravel::Result<String> {
    let tenant = registry::known(tenant.into()).await?;
    let token = str::random(64);
    let (user_id, redirect) = (user_id.to_string(), redirect.into());

    central(|| async {
        db::table("tenant_impersonations")
            .filter(col("expires_at").is_past())
            .delete()
            .await?;
        db::table("tenant_impersonations")
            .insert(values! {
                token: &token,
                tenant_id: tenant.id.as_str(),
                user_id: user_id,
                redirect: redirect,
                expires_at: laravel::now().plus(60.seconds()),
            })
            .await
    })
    .await?;

    Ok(token)
}

/// Trades `token` for the user to log in. Call it in a request for the tenant that the token was
/// made for.
///
/// # Errors
///
/// Returns an error with the status 403 when the token doesn't exist, expired, was used, or is
/// for another tenant. Returns an error when no tenant is active, or when a query fails.
pub async fn finish(token: &str) -> laravel::Result<Impersonation> {
    let tenant = tenant::current()?;

    central(|| async {
        let found = db::table("tenant_impersonations")
            .select(["user_id", "redirect"])
            .filter(col("token").eq(token))
            .filter(col("tenant_id").eq(tenant.as_str()))
            .filter(col("expires_at").is_future())
            .get::<Impersonation>()
            .await?
            .pop();
        // Only one request deletes the row, so a token works once.
        let used = db::table("tenant_impersonations")
            .filter(col("token").eq(token))
            .delete()
            .await?;

        match found {
            Some(impersonation) if used == 1 => Ok(impersonation),
            _ => Err(Error::InvalidImpersonation.into()),
        }
    })
    .await
}
