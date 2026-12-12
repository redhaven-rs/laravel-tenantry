mod common;

use common::{Project, User, assert_stopped, names, seed};
use laravel::model::{BelongsTo, HasMany, HasManyThrough, HasOne};
use laravel::model::{Draft, Hooks, create, model, row, update};
use laravel::testing::prelude::*;
use laravel_tenantry::{Error, TenantModel, TenantryServiceProvider, central, run, scope};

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

#[laravel_tenantry::tenant_model]
#[model(table = "projects")]
struct Board {
    id: i64,
    tenant_id: i64,
    user_id: i64,
    name: String,
    #[has_many(foreign_key = "project_id", filter = Task::scope())]
    tasks: HasMany<Task>,
    #[has_many(foreign_key = "project_id", filter = Task::scope() & Task::name.ne("Done"))]
    open_tasks: HasMany<Task>,
    #[belongs_to]
    user: BelongsTo<User>,
}

#[laravel_tenantry::tenant_model]
#[model]
struct Task {
    id: i64,
    tenant_id: i64,
    project_id: i64,
    name: String,
    #[belongs_to(foreign_key = "project_id", filter = Board::scope())]
    board: BelongsTo<Board>,
}

/// An application in which `projects` and `tasks` are tenant tables.
fn with_tasks() -> Application {
    common::configure()
        .with_providers(|providers| {
            let tenantry = TenantryServiceProvider::new().tenant_model::<Project>();
            providers.add(tenantry.tenant_model::<Task>());
        })
        .refresh_database()
        .create()
}

/// Alpha has the tasks Draft and Done in tenant 1, and a task of tenant 2 that names it. Returns
/// Taylor.
async fn seed_tasks() -> laravel::Result<User> {
    let taylor = seed().await?;
    let alpha = common::project("Alpha").await?;
    let task = |tenant_id, name: &str| {
        row!(Task {
            tenant_id,
            project_id: alpha,
            name
        })
    };
    let tasks = [task(1, "Draft"), task(1, "Done"), task(2, "Stray")];
    central(|| Task::insert(tasks)).await?;
    Ok(taylor)
}

#[laravel::test(app = with_tasks)]
async fn a_relationship_to_a_tenant_model_reads_the_rows_of_the_tenant(
    _app: Application,
) -> laravel::Result<()> {
    seed_tasks().await?;
    let alpha = || {
        Board::query()
            .filter(Board::name.eq("Alpha"))
            .first_or_fail()
    };
    let alpha = central(alpha).await?;

    let in_tenant_2 = run(2, || alpha.tasks().pluck(Task::name)).await?;
    assert_eq!(in_tenant_2, ["Stray"]);
    run(1, || async {
        let tasks = alpha.tasks().order_by(Task::id).pluck(Task::name).await?;
        assert_eq!(tasks, ["Draft", "Done"]);
        assert_eq!(alpha.open_tasks().pluck(Task::name).await?, ["Draft"]);
        let with_tasks = Board::ours().has(Board::tasks).pluck(Board::name);
        assert_eq!(with_tasks.await?, ["Alpha"]);

        let draft = Task::ours().filter(Task::name.eq("Draft")).first_or_fail();
        let board = draft.await?.board().pluck(Board::name).await?;
        assert_eq!(board, ["Alpha"]);
        Ok(())
    })
    .await
}

#[laravel::test(app = with_tasks)]
async fn a_relationship_to_a_central_model_needs_no_filter(
    _app: Application,
) -> laravel::Result<()> {
    seed().await?;

    let owner = run(1, || async {
        let alpha = Board::ours().filter(Board::name.eq("Alpha"));
        alpha.first_or_fail().await?.user().pluck(User::name).await
    });
    assert_eq!(owner.await?, ["Taylor"]);
    Ok(())
}

#[model(table = "projects")]
struct Folder {
    id: i64,
    tenant_id: i64,
    user_id: i64,
    name: String,
    #[has_many(foreign_key = "project_id")]
    tasks: HasMany<Task>,
}

#[model(table = "tasks")]
struct Chore {
    id: i64,
    tenant_id: i64,
    project_id: i64,
    name: String,
    #[belongs_to(foreign_key = "project_id")]
    board: BelongsTo<Board>,
}

#[model(table = "users")]
struct Owner {
    id: i64,
    name: String,
    #[has_one(foreign_key = "user_id")]
    project: HasOne<Option<Project>>,
    #[has_many(foreign_key = "user_id", filter = Board::scope())]
    boards: HasMany<Board>,
    #[has_many_through(Owner::boards, Board::tasks)]
    tasks: HasManyThrough<Task>,
    #[has_many(foreign_key = "user_id", filter = scope(Folder::tenant_id))]
    folders: HasMany<Folder>,
    #[has_many_through(Owner::folders, Folder::tasks)]
    folder_tasks: HasManyThrough<Task>,
}

/// The models above aren't tenant models, so their relationships aren't checked when they compile.
/// The guard stops each one without a filter when it runs.
#[laravel::test(app = with_tasks)]
async fn the_guard_stops_each_kind_of_relationship_without_a_filter(
    _app: Application,
) -> laravel::Result<()> {
    let taylor = seed_tasks().await?.id;

    run(1, || async {
        let taylor = Owner::query().filter(Owner::id.eq(taylor));
        let taylor = taylor.first_or_fail().await?;
        let chore = Chore::query().filter(scope(Chore::tenant_id));
        let chore = chore.order_by(Chore::id).first_or_fail().await?;
        assert_stopped!(
            Error::Unscoped { .. },
            [
                taylor.project().get(),
                chore.board().get(),
                taylor.folder_tasks().get(),
            ]
        );

        let tasks = taylor.tasks().order_by(Task::id).pluck(Task::name);
        assert_eq!(tasks.await?, ["Draft", "Done"]);
        Ok(())
    })
    .await
}
