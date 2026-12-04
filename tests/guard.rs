mod common;

use common::{Project, User, assert_stopped, names, seed, statements};
use laravel::db::{self, col};
use laravel::model::update;
use laravel::testing::prelude::*;
use laravel_tenantry::{Error, central, run};

fn tenant(id: i64) -> db::Condition {
    Project::tenant_id.eq(id)
}

#[laravel::test(app = common::create)]
async fn a_query_without_the_tenant_is_stopped_before_the_database(
    _app: Application,
) -> laravel::Result<()> {
    seed().await?;
    let statements = statements();

    run(1, || async {
        assert_stopped!(
            Error::Unscoped { .. },
            [
                Project::query().get(),
                Project::query().count(),
                Project::find(3),
                Project::query().filter(Project::name.eq("Gamma")).first(),
                Project::query().update().name("Lost"),
                Project::query().delete(),
                db::table("projects").get::<(i64,)>(),
                db::query!("select * from projects").select(),
                User::query()
                    .join("projects", col("projects.user_id").eq(User::id))
                    .get(),
                User::query().has(User::unscoped_projects).get(),
                User::query().with(User::unscoped_projects).first(),
                User::query()
                    .filter(db::exists(
                        db::table("projects").filter(col("projects.user_id").eq(User::id))
                    ))
                    .get(),
                Project::query().truncate(),
            ]
        );
        assert_stopped!(
            Error::UnscopedInsert { .. },
            [db::table("projects").insert(db::values! { user_id: 1, name: "Stray" })]
        );
    })
    .await;

    // The eager load reads its user first. On SQLite, `truncate` opens a transaction first.
    assert_eq!(
        *statements.lock().unwrap(),
        ["select `users`.* from `users` limit 1", "BEGIN", "ROLLBACK"]
    );
    assert_eq!(names().await?, ["Alpha", "Beta", "Gamma"]);
    Ok(())
}

#[laravel::test(app = common::create)]
async fn a_statement_outside_a_tenant_is_stopped(_app: Application) -> laravel::Result<()> {
    seed().await?;

    assert_stopped!(
        Error::Outside { .. },
        [
            Project::query().get(),
            Project::query()
                .filter(laravel_tenantry::scope(Project::tenant_id))
                .get(),
            Project::query().truncate(),
        ]
    );
    Ok(())
}

#[laravel::test(app = common::create)]
async fn a_query_with_the_tenant_runs(_app: Application) -> laravel::Result<()> {
    seed().await?;

    run(1, || async {
        let projects = Project::query().filter(tenant(1)).order_by(Project::id);
        assert_eq!(projects.pluck(Project::name).await?, ["Alpha", "Beta"]);
        assert_eq!(Project::query().filter(tenant(1)).count().await?, 2);
        assert!(Project::query().filter(tenant(1)).find(3).await?.is_none());

        let owners = User::query()
            .join("projects", col("projects.user_id").eq(User::id))
            .filter(col("projects.tenant_id").eq(1));
        assert_eq!(owners.pluck(User::name).await?, ["Taylor", "Taylor"]);
        let owners = User::query().filter(db::exists(
            db::table("projects")
                .filter(col("projects.user_id").eq(User::id))
                .filter(col("projects.tenant_id").eq(1)),
        ));
        assert_eq!(owners.pluck(User::name).await?, ["Taylor"]);

        Project::query()
            .filter(tenant(1))
            .update()
            .name("Ours")
            .await?;
        assert_eq!(names().await?, ["Ours", "Ours", "Gamma"]);
        Project::query().filter(tenant(1)).delete().await?;
        assert_eq!(names().await?, ["Gamma"]);
        Ok(())
    })
    .await
}

#[laravel::test(app = common::create)]
async fn a_model_that_was_read_saves_and_deletes_itself(_app: Application) -> laravel::Result<()> {
    seed().await?;

    run(1, || async {
        let mut alpha = Project::query().filter(tenant(1)).find_or_fail(1).await?;
        update!(alpha { name: "Aleph" }).await?;
        assert_eq!(names().await?, ["Aleph", "Beta", "Gamma"]);
        alpha.delete().await?;
        assert_eq!(names().await?, ["Beta", "Gamma"]);
        Ok(())
    })
    .await
}

#[laravel::test(app = common::create)]
async fn other_tables_and_central_work_are_not_guarded(_app: Application) -> laravel::Result<()> {
    seed().await?;

    assert_eq!(User::query().count().await?, 2);
    assert_eq!(central(|| Project::query().count()).await?, 3);
    let owners = User::query().has(User::unscoped_projects);
    assert_eq!(central(|| owners.count()).await?, 1);
    Ok(())
}

#[laravel::test(app = common::create)]
async fn a_query_built_in_central_work_but_awaited_outside_it_is_stopped(
    _app: Application,
) -> laravel::Result<()> {
    seed().await?;

    let query = central(|| async { Project::query() }).await;
    assert_stopped!(Error::Outside { .. }, [query.get()]);
    Ok(())
}
