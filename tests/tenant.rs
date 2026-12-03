mod common;

use common::{Project, User, assert_stopped, names, seed};
use laravel::model::create;
use laravel::queue::{Queueable, job};
use laravel::testing::prelude::*;
use laravel_tenantry::{Error, central, id, run, scope};

/// The names of the current tenant's projects.
async fn ours() -> laravel::Result<Vec<String>> {
    let projects = Project::query().filter(scope(Project::tenant_id));
    projects.order_by(Project::id).pluck(Project::name).await
}

#[laravel::test(app = common::create)]
async fn id_returns_the_tenant_that_the_work_runs_as(_app: Application) -> laravel::Result<()> {
    assert_eq!(run(7, async { id::<i64>() }).await?, 7);
    assert_eq!(run("acme", async { id::<String>() }).await?, "acme");

    assert_stopped!(Error::NoTenant, [async { id::<i64>() }]);
    assert_stopped!(Error::NoTenant, [central(async { id::<i64>() })]);
    let spawned = async { laravel::task::spawn(async { id::<i64>() }).await? };
    assert_stopped!(Error::NoTenant, [run(7, spawned)]);
    assert_stopped!(
        Error::MismatchedId { .. },
        [run("acme", async { id::<i64>() })]
    );
    Ok(())
}

#[laravel::test(app = common::create)]
async fn scope_filters_on_the_tenant(_app: Application) -> laravel::Result<()> {
    seed().await?;

    assert_eq!(run(1, ours()).await?, ["Alpha", "Beta"]);
    assert_eq!(run(2, ours()).await?, ["Gamma"]);
    assert_eq!(central(ours()).await?, ["Alpha", "Beta", "Gamma"]);
    Ok(())
}

/// An application without a tenant table, so that only `scope` keeps tenants apart.
fn unguarded() -> Application {
    common::configure().create()
}

#[laravel::test(app = unguarded)]
async fn scope_keeps_tenants_apart_without_the_guard(_app: Application) -> laravel::Result<()> {
    seed().await?;

    assert_eq!(ours().await?, [""; 0]);
    assert_eq!(run(1, ours()).await?, ["Alpha", "Beta"]);

    // `name` stands in for the column of a tenant with a text ID.
    let named = async || {
        let projects = Project::query().filter(scope(Project::name));
        projects.pluck(Project::name).await
    };
    assert_eq!(run("Gamma", named()).await?, ["Gamma"]);
    Ok(())
}

#[laravel::test(app = common::create)]
async fn the_innermost_run_or_central_decides_the_tenant(_app: Application) -> laravel::Result<()> {
    seed().await?;

    run(1, async {
        assert_eq!(run(2, ours()).await?, ["Gamma"]);
        assert_eq!(central(ours()).await?, ["Alpha", "Beta", "Gamma"]);
        assert_eq!(ours().await?, ["Alpha", "Beta"]);
        Ok::<_, laravel::Error>(())
    })
    .await?;
    central(async {
        assert_eq!(run(2, ours()).await?, ["Gamma"]);
        assert_stopped!(Error::Unscoped { .. }, [run(2, Project::query().get())]);
        Ok(())
    })
    .await
}

#[laravel::test(app = common::create)]
async fn tenants_that_run_at_the_same_time_stay_apart(_app: Application) -> laravel::Result<()> {
    seed().await?;

    let (first, second) = tokio::join!(run(1, ours()), run(2, ours()));
    assert_eq!(first?, ["Alpha", "Beta"]);
    assert_eq!(second?, ["Gamma"]);
    Ok(())
}

#[laravel::test(app = common::create)]
async fn a_relationship_filters_on_the_tenant(_app: Application) -> laravel::Result<()> {
    seed().await?;
    let taylor = User::find_or_fail(1).await?;
    let projects = async || {
        let projects = taylor.projects().order_by(Project::id);
        projects.pluck(Project::name).await
    };

    assert_eq!(run(1, projects()).await?, ["Alpha", "Beta"]);
    assert_eq!(run(2, projects()).await?, ["Gamma"]);
    run(2, async {
        let owners = User::query().has(User::projects).with(User::projects);
        let owners = owners.get().await?;
        assert_eq!(owners.len(), 1);
        assert_eq!(owners[0].projects.len(), 1);
        assert_eq!(owners[0].projects[0].name, "Gamma");
        Ok(())
    })
    .await
}

#[laravel::test(app = common::create)]
async fn a_query_built_outside_the_tenant_is_stopped(_app: Application) -> laravel::Result<()> {
    seed().await?;

    // The argument runs before `run` does, so `scope` sees no tenant.
    let outside = Project::query().filter(scope(Project::tenant_id));
    assert_stopped!(Error::Unscoped { .. }, [run(1, outside.get())]);
    Ok(())
}

#[laravel::test(app = common::create)]
async fn a_creating_hook_gives_a_new_model_its_tenant(_app: Application) -> laravel::Result<()> {
    seed().await?;
    let delta = || {
        create!(Project {
            user_id: 2,
            name: "Delta"
        })
    };

    assert_eq!(run(2, delta()).await?.tenant_id, 2);
    assert_stopped!(Error::NoTenant, [delta()]);
    assert_eq!(names().await?, ["Alpha", "Beta", "Gamma", "Delta"]);
    assert_eq!(run(2, ours()).await?, ["Gamma", "Delta"]);
    Ok(())
}

#[derive(Queueable)]
struct RenameProjects {
    tenant_id: Option<i64>,
    name: String,
}

#[job]
impl RenameProjects {
    async fn handle(self) -> laravel::Result<()> {
        let rename = async {
            let projects = Project::query().filter(scope(Project::tenant_id));
            projects.update().name(self.name).await
        };
        match self.tenant_id {
            Some(tenant_id) => run(tenant_id, rename).await?,
            None => rename.await?,
        };
        Ok(())
    }
}

#[laravel::test(app = common::create)]
async fn a_job_runs_as_the_tenant_that_it_carries(app: Application) -> laravel::Result<()> {
    seed().await?;
    let rename = |tenant_id| RenameProjects {
        tenant_id,
        name: "Ours".to_owned(),
    };

    app.job(rename(Some(1))).await.assert_succeeded();
    assert_eq!(names().await?, ["Ours", "Ours", "Gamma"]);

    app.job(rename(None)).await.assert_failed_with::<Error>();
    assert_eq!(names().await?, ["Ours", "Ours", "Gamma"]);
    Ok(())
}

#[laravel::test(app = common::create)]
async fn migrate_needs_a_tenant_database(_app: Application) -> laravel::Result<()> {
    assert_stopped!(Error::NoTenantDatabase, [laravel_tenantry::migrate(1)]);
    Ok(())
}
