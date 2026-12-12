mod common;

use common::{Project, assert_stopped, names, seed};
use laravel::model::{Draft, Hooks, create, model, update};
use laravel::testing::prelude::*;
use laravel_tenantry::{Error, TenantModel, TenantryServiceProvider, central, run};

#[laravel::test(app = common::create)]
async fn a_tenant_model_gets_its_tenant_on_create(_app: Application) -> laravel::Result<()> {
    seed().await?;
    let delta = || {
        create!(Project {
            user_id: 2,
            name: "Delta"
        })
    };
    let epsilon = || {
        create!(Project {
            tenant_id: 1,
            user_id: 2,
            name: "Epsilon"
        })
    };

    assert_eq!(run(2, &delta).await?.tenant_id, 2);
    assert_eq!(run(2, &epsilon).await?.tenant_id, 2);
    assert_stopped!(
        Error::NoTenant,
        [delta(), central(&delta), central(&epsilon)]
    );
    assert_eq!(
        names().await?,
        ["Alpha", "Beta", "Gamma", "Delta", "Epsilon"]
    );
    Ok(())
}

#[laravel::test(app = common::create)]
async fn ours_is_the_query_of_the_current_tenant(_app: Application) -> laravel::Result<()> {
    seed().await?;
    let ours = || Project::ours().order_by(Project::id).pluck(Project::name);

    assert_eq!(run(1, ours).await?, ["Alpha", "Beta"]);
    assert_eq!(run(2, ours).await?, ["Gamma"]);
    assert_eq!(central(ours).await?, ["Alpha", "Beta", "Gamma"]);
    assert_stopped!(Error::Outside { .. }, [ours()]);

    let built_outside = Project::ours();
    assert_stopped!(Error::Unscoped { .. }, [run(1, || built_outside.get())]);
    Ok(())
}

/// An application without a tenant table, so that only the condition keeps tenants apart.
fn unguarded() -> Application {
    common::configure().refresh_database().create()
}

#[laravel::test(app = unguarded)]
async fn scope_matches_the_rows_of_the_current_tenant(_app: Application) -> laravel::Result<()> {
    seed().await?;
    let ours = || {
        let projects = Project::query().filter(Project::scope());
        projects.order_by(Project::id).pluck(Project::name)
    };

    assert_eq!(run(1, ours).await?, ["Alpha", "Beta"]);
    assert_eq!(run(2, ours).await?, ["Gamma"]);
    assert_eq!(central(ours).await?, ["Alpha", "Beta", "Gamma"]);
    assert_eq!(ours().await?, [""; 0]);
    Ok(())
}

#[laravel_tenantry::tenant_model]
#[model(table = "projects", hooks)]
struct Plan {
    id: i64,
    tenant_id: i64,
    user_id: i64,
    name: String,
}

#[laravel_tenantry::hooks]
impl Hooks for Plan {
    #[expect(
        clippy::unused_async_trait_impl,
        reason = "the trait declares the hook async"
    )]
    async fn creating(plan: &mut Draft<Self>) -> laravel::Result<()> {
        let tenant = plan.get(Plan::tenant_id).copied().unwrap_or_default();
        let name = plan.get(Plan::name).cloned().unwrap_or_default();
        plan.set(Plan::name, format!("{name} of {tenant}"));
        Ok(())
    }
}

#[laravel::test(app = common::create)]
async fn the_own_hook_of_a_tenant_model_runs_after_its_tenant_is_set(
    _app: Application,
) -> laravel::Result<()> {
    let plan = || {
        create!(Plan {
            tenant_id: 1,
            user_id: 1,
            name: "Plan"
        })
    };

    let created = run(2, &plan).await?;
    assert_eq!(
        (created.tenant_id, created.name),
        (2, "Plan of 2".to_owned())
    );
    assert_stopped!(Error::NoTenant, [plan(), central(&plan)]);
    assert_eq!(names().await?, ["Plan of 2"]);
    Ok(())
}

#[laravel_tenantry::tenant_model]
#[model(table = "projects", hooks)]
struct Sketch {
    id: i64,
    tenant_id: i64,
    user_id: i64,
    name: String,
}

#[laravel_tenantry::hooks]
impl Hooks for Sketch {
    fn creating(sketch: &mut Draft<Self>) -> impl Future<Output = laravel::Result<()>> + Send {
        let tenant = sketch.get(Sketch::tenant_id).copied();
        sketch.set(Sketch::name, format!("Sketch of {tenant:?}"));
        async move {
            if tenant == Some(3) {
                Err(laravel::Error::msg("tenant 3"))
            } else {
                Ok(())
            }
        }
    }
}

#[laravel::test(app = common::create)]
async fn a_hook_that_returns_a_future_runs_after_its_tenant_is_set(
    _app: Application,
) -> laravel::Result<()> {
    let sketch = || {
        create!(Sketch {
            user_id: 1,
            name: "Sketch"
        })
    };

    assert_eq!(run(2, &sketch).await?.name, "Sketch of Some(2)");
    assert_stopped!(Error::NoTenant, [sketch()]);
    let error = run(3, &sketch).await.unwrap_err();
    assert_eq!(error.to_string(), "tenant 3");
    assert_eq!(names().await?, ["Sketch of Some(2)"]);
    Ok(())
}

#[laravel_tenantry::tenant_model]
#[model(table = "projects", hooks)]
struct Milestone {
    id: i64,
    tenant_id: i64,
    user_id: i64,
    name: String,
}

#[laravel_tenantry::hooks]
impl Hooks for Milestone {}

#[laravel::test(app = common::create)]
async fn hooks_without_creating_get_one_that_sets_the_tenant(
    _app: Application,
) -> laravel::Result<()> {
    let milestone = || {
        create!(Milestone {
            user_id: 1,
            name: "Milestone"
        })
    };

    assert_eq!(run(2, &milestone).await?.tenant_id, 2);
    assert_stopped!(Error::NoTenant, [milestone()]);
    Ok(())
}

#[laravel_tenantry::tenant_model(column = team_id)]
#[model]
struct Document {
    #[key]
    uuid: String,
    team_id: i64,
    title: String,
}

/// An application whose tenant table comes from the tenant model `Document`.
fn with_documents() -> Application {
    common::configure()
        .with_providers(|providers| {
            providers.add(TenantryServiceProvider::new().tenant_model::<Document>());
        })
        .refresh_database()
        .create()
}

#[laravel::test(app = with_documents)]
async fn a_tenant_model_names_its_column_and_its_key(_app: Application) -> laravel::Result<()> {
    let titles = || Document::ours().pluck(Document::title);

    run(1, || async {
        let mut plan = create!(Document {
            uuid: "a",
            title: "Plan"
        })
        .await?;
        assert_eq!(plan.team_id, 1);
        assert_eq!(titles().await?, ["Plan"]);
        assert_eq!(run(2, titles).await?, [""; 0]);

        let error = Document::query().get().await.unwrap_err();
        assert!(
            error
                .to_string()
                .contains("tenant table `documents` without a `team_id`")
        );

        update!(plan { title: "Final" }).await?;
        assert_eq!(titles().await?, ["Final"]);
        Ok(())
    })
    .await
}
