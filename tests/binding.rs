mod common;

use common::{Project, User, project, seed, tenant_id};
use laravel::http::Request;
use laravel::prelude::*;
use laravel::testing::prelude::*;
use laravel_tenantry::{Error, Ours, TenantryServiceProvider, by, central, tenants};

async fn show(project: Ours<Project>) -> String {
    project.name.clone()
}

async fn plain(project: Project) -> String {
    project.name
}

async fn shared(project: Ours<Project>, request: Request) -> laravel::Result<String> {
    let again: Ours<Project> = request.model("project").await?;
    let error = request.model::<Project>("project").await.err();
    let unscoped = error
        .is_some_and(|error| matches!(error.downcast_ref::<Error>(), Some(Error::Unscoped { .. })));
    Ok(format!(
        "{} {} {unscoped}",
        project.name,
        again.into_inner().name
    ))
}

fn web(route: &mut Router) {
    route.get("/projects/{project}", show);
    route.get("/plain/{project}", plain);
    route.get("/shared/{project}", shared);
    route.get("/named/{project:name}", show);
    route
        .get("/users/{user}/projects/{project}", show)
        .scope_bindings();
    route
        .get("/users/{user}/owned/{project}", plain)
        .scope_bindings();
    route.get("/users/{user}/named/{project:name}", plain);
}

/// An application with one database, in which `projects` is a tenant table, and the header
/// `X-Tenant` names the tenant `1` or `2`.
fn app() -> Application {
    common::configure()
        .with_providers(|providers| {
            let tenantry = TenantryServiceProvider::new()
                .tenant_model::<Project>()
                .identify(by::header("X-Tenant"));
            providers.add(tenantry);
        })
        .with_routing(|routing, _| {
            routing.web(web);
        })
        .refresh_database()
        .seed(async || {
            tenants::create().id(tenant_id("1")).await?;
            tenants::create().id(tenant_id("2")).await?;
            Ok(())
        })
        .create()
}

/// The ID of the user with the name `name`.
async fn user(name: &str) -> laravel::Result<i64> {
    let ids = User::query().filter(User::name.eq(name)).pluck(User::id);
    Ok(central(|| ids).await?[0])
}

#[laravel::test(app = app)]
async fn a_handler_that_takes_ours_finds_a_project_of_its_tenant(
    app: Application,
) -> laravel::Result<()> {
    seed().await?;
    let alpha = project("Alpha").await?;
    let gamma = project("Gamma").await?;
    let get = async |tenant: &str, url: String| app.get(url).header("X-Tenant", tenant).await;

    let found = get("1", format!("/projects/{alpha}")).await;
    assert_eq!(found.assert_ok().text(), "Alpha");
    let found = get("2", format!("/projects/{gamma}")).await;
    assert_eq!(found.assert_ok().text(), "Gamma");
    get("2", format!("/projects/{alpha}"))
        .await
        .assert_not_found()
        .assert_dont_see("Alpha");
    get("1", format!("/projects/{gamma}"))
        .await
        .assert_not_found()
        .assert_dont_see("Gamma");
    get("1", "/projects/0".to_owned()).await.assert_not_found();
    get("1", "/projects/alpha".to_owned())
        .await
        .assert_not_found();
    Ok(())
}

#[laravel::test(app = app)]
async fn ours_needs_a_tenant(app: Application) -> laravel::Result<()> {
    seed().await?;
    let alpha = project("Alpha").await?;

    app.get(format!("/projects/{alpha}"))
        .await
        .assert_status(500)
        .assert_see("no tenant is active");
    Ok(())
}

#[laravel::test(app = app)]
async fn the_guard_stops_a_handler_that_takes_the_model(app: Application) -> laravel::Result<()> {
    seed().await?;
    let alpha = project("Alpha").await?;

    app.get(format!("/plain/{alpha}"))
        .header("X-Tenant", "1")
        .await
        .assert_status(500)
        .assert_see("without a `tenant_id` condition");
    Ok(())
}

#[laravel::test(app = app)]
async fn a_request_shares_ours_but_not_the_model(app: Application) -> laravel::Result<()> {
    seed().await?;
    let alpha = project("Alpha").await?;

    let shared = app
        .get(format!("/shared/{alpha}"))
        .header("X-Tenant", "1")
        .await;
    assert_eq!(shared.assert_ok().text(), "Alpha Alpha true");
    Ok(())
}

#[laravel::test(app = app)]
async fn ours_fails_on_a_parameter_that_names_a_field(app: Application) -> laravel::Result<()> {
    seed().await?;

    for tenant in ["1", "2"] {
        app.get("/named/Alpha")
            .header("X-Tenant", tenant)
            .await
            .assert_status(500)
            .assert_see("only a `#[model]` is found by the field");
    }
    Ok(())
}

#[laravel::test(app = app)]
async fn ours_finds_a_project_by_its_own_parameter_with_scope_bindings(
    app: Application,
) -> laravel::Result<()> {
    let taylor = seed().await?.id;
    let abigail = user("Abigail").await?;
    let alpha = project("Alpha").await?;
    let get = async |tenant: &str, url: String| app.get(url).header("X-Tenant", tenant).await;

    let found = get("1", format!("/users/{abigail}/projects/{alpha}")).await;
    assert_eq!(found.assert_ok().text(), "Alpha");
    get("2", format!("/users/{taylor}/projects/{alpha}"))
        .await
        .assert_not_found();

    let owned = get("1", format!("/users/{taylor}/owned/{alpha}")).await;
    assert_eq!(owned.assert_ok().text(), "Alpha");
    get("1", format!("/users/{abigail}/owned/{alpha}"))
        .await
        .assert_not_found();
    get("2", format!("/users/{taylor}/owned/{alpha}"))
        .await
        .assert_not_found();

    let named = get("1", format!("/users/{taylor}/named/Alpha")).await;
    assert_eq!(named.assert_ok().text(), "Alpha");
    get("1", format!("/users/{abigail}/named/Alpha"))
        .await
        .assert_not_found();
    get("2", format!("/users/{taylor}/named/Alpha"))
        .await
        .assert_not_found();
    Ok(())
}
