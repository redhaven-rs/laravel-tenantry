mod common;

use common::tenant_id;

use common::{assert_stopped, with_provider};
use laravel::testing::prelude::*;
use laravel_tenantry::impersonation::{self, Impersonation};
use laravel_tenantry::{Error, TenantryServiceProvider, by, run, tenants};

/// An application with the tenants `acme` and `globex`.
fn app() -> Application {
    with_provider(TenantryServiceProvider::new().identify(by::domain()))
}

async fn tenants() -> laravel::Result<()> {
    tenants::create().id(tenant_id("acme")).await?;
    tenants::create().id(tenant_id("globex")).await?;
    Ok(())
}

#[laravel::test(app = app)]
async fn a_token_logs_in_one_user_of_its_tenant_once(_app: Application) -> laravel::Result<()> {
    tenants().await?;

    let token = impersonation::start(tenant_id("acme"), 5, "/dashboard").await?;

    assert_eq!(token.len(), 64);
    assert_eq!(
        run(tenant_id("acme"), || impersonation::finish(&token)).await?,
        Impersonation {
            user_id: "5".to_owned(),
            redirect: "/dashboard".to_owned(),
        }
    );
    assert_stopped!(
        Error::InvalidImpersonation,
        [run(tenant_id("acme"), || impersonation::finish(&token))]
    );
    Ok(())
}

#[laravel::test(app = app)]
async fn a_token_logs_in_once_when_two_requests_trade_it_at_once(
    _app: Application,
) -> laravel::Result<()> {
    tenants().await?;
    let token = impersonation::start(tenant_id("acme"), 5, "/").await?;

    let finish = || run(tenant_id("acme"), || impersonation::finish(&token));
    let (one, two) = tokio::join!(finish(), finish());

    let stopped: Vec<_> = [one, two].into_iter().filter_map(Result::err).collect();
    assert_eq!(stopped.len(), 1);
    assert!(matches!(
        stopped[0].downcast_ref(),
        Some(Error::InvalidImpersonation)
    ));
    Ok(())
}

#[laravel::test(app = app)]
async fn a_token_does_not_work_on_another_tenant(_app: Application) -> laravel::Result<()> {
    tenants().await?;
    let token = impersonation::start(tenant_id("acme"), 5, "/").await?;

    assert_stopped!(
        Error::InvalidImpersonation,
        [
            run(tenant_id("globex"), || impersonation::finish(&token)),
            // The failed attempt used the token up.
            run(tenant_id("acme"), || impersonation::finish(&token)),
            run(tenant_id("acme"), || impersonation::finish("no-such-token")),
        ]
    );
    assert_stopped!(Error::NoTenant, [impersonation::finish(&token)]);
    assert_stopped!(
        Error::UnknownTenant { .. },
        [impersonation::start(tenant_id("nobody"), 5, "/")]
    );
    Ok(())
}

#[laravel::test(app = app)]
async fn a_token_expires_after_a_minute(app: Application) -> laravel::Result<()> {
    tenants().await?;
    let fresh = impersonation::start(tenant_id("acme"), 5, "/").await?;
    let stale = impersonation::start(tenant_id("acme"), 6, "/").await?;

    app.travel(59.seconds());
    assert_eq!(
        run(tenant_id("acme"), || impersonation::finish(&fresh))
            .await?
            .user_id,
        "5"
    );

    app.travel(2.seconds());
    assert_stopped!(
        Error::InvalidImpersonation,
        [run(tenant_id("acme"), || impersonation::finish(&stale))]
    );
    Ok(())
}

#[laravel::test(app = app)]
async fn a_deleted_tenant_loses_its_tokens(app: Application) -> laravel::Result<()> {
    laravel::storage::fake("local")?;
    laravel::storage::fake("public")?;
    tenants().await?;
    impersonation::start(tenant_id("acme"), 5, "/").await?;

    tenants::delete(tenant_id("acme")).await?;

    app.assert_database_count("tenant_impersonations", 0).await;
    Ok(())
}
