mod common;

use common::{Project, User, assert_stopped, names, panic_of, project, seed, statements};
use laravel::config::database::ConnectionConfig;
use laravel::db::{self, col};
use laravel::model::{create, model, row, update};
use laravel::testing::prelude::*;
use laravel_tenantry::{Error, TenantTable, TenantryServiceProvider, central, run, scope};
use serde_json::json;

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
            ]
        );
        // SQLite has no `truncate` statement, so there it is a `delete` of each row.
        assert_stopped!(
            Error::Unscoped { .. } | Error::Unchecked { .. },
            [Project::query().truncate()]
        );
        assert_stopped!(
            Error::UnscopedInsert { .. },
            [db::table("projects").insert(db::values! { user_id: 1, name: "Stray" })]
        );
    })
    .await;

    // The eager load reads its user first. On SQLite, `truncate` opens a transaction first.
    let reached: Vec<_> = statements.lock().unwrap().drain(..).collect();
    let reached = reached
        .iter()
        .filter(|sql| !["BEGIN", "ROLLBACK"].contains(&sql.as_str()));
    let reached: Vec<_> = reached.map(|sql| sql.replace(['`', '"'], "")).collect();
    assert_eq!(reached, ["select users.* from users limit 1"]);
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
        let gamma = project("Gamma").await?;
        assert!(
            Project::query()
                .filter(tenant(1))
                .find(gamma)
                .await?
                .is_none()
        );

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
        let alpha = project("Alpha").await?;
        let mut alpha = Project::query()
            .filter(tenant(1))
            .find_or_fail(alpha)
            .await?;
        update!(alpha { name: "Aleph" }).await?;
        assert_eq!(names().await?, ["Aleph", "Beta", "Gamma"]);
        alpha.delete().await?;
        assert_eq!(names().await?, ["Beta", "Gamma"]);
        Ok(())
    })
    .await
}

#[laravel::test(app = common::create)]
async fn a_new_model_is_the_only_row_that_is_read_by_its_key(
    _app: Application,
) -> laravel::Result<()> {
    let taylor = seed().await?;
    let gamma = project("Gamma").await?;

    run(1, || async {
        // MySQL returns no inserted row, so there the framework reads the new model by its key.
        let project = |name: &'static str| {
            create!(Project {
                user_id: taylor.id,
                name
            })
        };
        let (delta, zeta) = tokio::try_join!(project("Delta"), project("Zeta"))?;
        assert_eq!((delta.name, zeta.name), ("Delta".into(), "Zeta".into()));
        assert_stopped!(Error::Unscoped { .. }, [Project::find(gamma)]);

        let epsilon = row!(Project {
            tenant_id: 1,
            user_id: taylor.id,
            name: "Epsilon"
        });
        Project::insert([epsilon]).await?;
        assert_stopped!(Error::Unscoped { .. }, [Project::find(gamma)]);
        Ok(())
    })
    .await
}

/// After an insert on MySQL, the place in the code that inserted can read the new row by its key.
/// An insert on another database returns its row, so it lets no read through.
#[laravel::test(app = common::create)]
async fn only_an_insert_on_mysql_lets_a_read_by_the_key_through(
    _app: Application,
) -> laravel::Result<()> {
    let manager = db::manager();
    manager.add_connection("sqlite", ConnectionConfig::new("sqlite::memory:"));
    // The guard stops a statement before it reaches the database, so this MySQL needs no server.
    manager.add_connection(
        "mysql",
        ConnectionConfig::new("mysql://root@127.0.0.1:1/none"),
    );
    // Each statement comes from this one place in the code.
    let send = |connection: &str, sql: &'static str| {
        let connection = db::manager().connection(connection);
        async move { connection?.query(sql).statement().await.map(drop) }
    };

    run(1, || async {
        send(
            "sqlite",
            "create table projects (id integer primary key, tenant_id integer)",
        )
        .await?;
        send("sqlite", "insert into projects (tenant_id) values (1)").await?;
        assert_stopped!(
            Error::Unscoped { .. },
            [send("mysql", "select * from projects where id = 1")]
        );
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

/// The framework's database assertions read the whole table, so they run in `central`.
#[laravel::test(app = common::create)]
async fn a_database_assertion_on_a_tenant_table_runs_in_central(
    app: Application,
) -> laravel::Result<()> {
    seed().await?;
    let assertions = || {
        [
            app.assert_database_count("projects", 3),
            app.assert_database_has("projects", json!({ "tenant_id": 2, "name": "Gamma" })),
            app.assert_database_missing("projects", json!({ "tenant_id": 1, "name": "Gamma" })),
        ]
    };

    for assertion in assertions() {
        assert_eq!(central(|| panic_of(assertion)).await, None);
    }
    for assertion in assertions() {
        let stopped = panic_of(assertion).await.expect("the assertion passed");
        assert!(
            stopped.contains("no tenant is active")
                && stopped.contains("`laravel_tenantry::central`"),
            "{stopped}"
        );
    }
    for assertion in assertions() {
        let stopped = run(1, || panic_of(assertion)).await;
        let stopped = stopped.expect("the assertion passed");
        assert!(
            stopped.contains("without a `tenant_id` condition"),
            "{stopped}"
        );
    }
    Ok(())
}

#[model]
struct Document {
    #[key]
    uuid: String,
    team_id: i64,
    title: String,
}

/// An application in which `documents` names its own tenant column and its own key.
fn renamed() -> Application {
    let documents = TenantTable::new("documents").column("team_id").key("uuid");
    common::configure()
        .with_providers(|providers| {
            providers.add(TenantryServiceProvider::new().tenant_table(documents));
        })
        .refresh_database()
        .create()
}

#[laravel::test(app = renamed)]
async fn a_table_names_its_tenant_column_and_its_key(_app: Application) -> laravel::Result<()> {
    let ours = || Document::query().filter(scope(Document::team_id));

    run(1, || async {
        let mut plan = create!(Document {
            uuid: "a",
            team_id: 1,
            title: "Plan"
        })
        .await?;
        assert_eq!(ours().pluck(Document::title).await?, ["Plan"]);
        assert_eq!(run(2, || ours().count()).await?, 0);

        let error = Document::query().get().await.unwrap_err();
        assert!(error.to_string().contains("without a `team_id` condition"));
        let stray = db::table("documents").insert(db::values! { uuid: "b", title: "Stray" });
        let error = stray.await.unwrap_err();
        assert!(error.to_string().contains("sets no `team_id`"));

        update!(plan { title: "Final" }).await?;
        assert_eq!(ours().pluck(Document::title).await?, ["Final"]);
        plan.delete().await?;
        assert_eq!(ours().count().await?, 0);
        Ok(())
    })
    .await
}

/// The guard's promise, checked by the database: a statement that the guard lets through
/// touches the rows of one tenant at most. The statements come from a small grammar. For each
/// one, the database counts the tenants of the rows that it touches.
#[laravel::test(app = common::create)]
#[expect(
    clippy::disallowed_types,
    reason = "the test sends SQL that it generates, with no value from outside the test"
)]
async fn a_statement_that_the_guard_passes_touches_one_tenant_at_most(
    _app: Application,
) -> laravel::Result<()> {
    use laravel::db::sqlx::AssertSqlSafe;

    let taylor = seed().await?.id;
    central(|| {
        Project::insert([row!(Project {
            tenant_id: 3,
            user_id: taylor,
            name: "Delta"
        })])
    })
    .await?;
    let app = db::manager().connection("app")?;

    let (mut passed, mut stopped, mut spanning) = (0, 0, 0);
    let mut broken = Vec::new();
    for (statement, probe) in grammar(taylor) {
        let count = central(|| app.query(AssertSqlSafe(probe)).scalar::<i64>()).await?;
        let tenants = count.unwrap_or_default();
        let sent = run(1, || async {
            let query = app.query(AssertSqlSafe(statement.clone()));
            if statement.starts_with("SELECT") {
                query.select().await.map(drop)
            } else {
                query.statement().await.map(drop)
            }
        });
        let guarded = match sent.await {
            Ok(()) => false,
            Err(error) if error.downcast_ref::<Error>().is_some() => true,
            Err(error) => return Err(error),
        };
        if guarded {
            stopped += 1;
        } else {
            passed += 1;
            if statement.starts_with("DELETE") {
                restore(taylor).await?;
            }
        }
        if tenants > 1 {
            spanning += 1;
            if !guarded {
                broken.push(format!("{statement}  -- {tenants} tenants"));
            }
        }
    }

    assert!(
        broken.is_empty(),
        "the guard passed statements on the rows of more than one tenant:\n{}",
        broken.join("\n")
    );
    assert!(
        passed > 0 && stopped > 0 && spanning > 0,
        "the grammar misses a case"
    );
    Ok(())
}

/// Statements on `projects`, each with a query that counts the tenants of the rows it touches.
fn grammar(user: i64) -> Vec<(String, String)> {
    let conditions = |on: &str| {
        let atoms = [
            format!("{on}tenant_id = 1"),
            format!("{on}tenant_id = 2"),
            format!("{on}tenant_id <> 1"),
            format!("{on}tenant_id > 0"),
            format!("{on}tenant_id IN (1, 2)"),
            format!("{on}tenant_id = {on}tenant_id"),
            format!("{on}name = 'Alpha'"),
            format!("{on}user_id = {user}"),
            "1 = 1".to_owned(),
        ];
        let mut conditions = Vec::new();
        for (at, a) in atoms.iter().enumerate() {
            conditions.push(a.clone());
            conditions.push(format!("NOT ({a})"));
            for b in &atoms[at..] {
                conditions.push(format!("({a}) AND ({b})"));
                conditions.push(format!("({a}) OR ({b})"));
            }
        }
        conditions
    };

    let mut statements = Vec::new();
    for condition in conditions("") {
        let probe = format!("SELECT COUNT(DISTINCT tenant_id) FROM projects WHERE {condition}");
        for statement in [
            format!("SELECT id FROM projects WHERE {condition}"),
            format!("UPDATE projects SET name = name WHERE {condition}"),
            format!("DELETE FROM projects WHERE {condition}"),
        ] {
            statements.push((statement, probe.clone()));
        }
    }
    for condition in conditions("p.") {
        let join = "FROM users u JOIN projects p ON p.user_id = u.id";
        statements.push((
            format!("SELECT u.name {join} WHERE {condition}"),
            format!("SELECT COUNT(DISTINCT p.tenant_id) {join} WHERE {condition}"),
        ));
    }
    for condition in conditions("projects.") {
        statements.push((
            format!(
                "SELECT name FROM users WHERE EXISTS \
                 (SELECT 1 FROM projects WHERE projects.user_id = users.id AND {condition})"
            ),
            format!(
                "SELECT COUNT(DISTINCT projects.tenant_id) FROM users \
                 JOIN projects ON projects.user_id = users.id WHERE {condition}"
            ),
        ));
    }
    statements
}

/// Puts back the projects that a statement could delete: Alpha and Beta of tenant 1, Gamma of
/// tenant 2, and Delta of tenant 3.
async fn restore(user_id: i64) -> laravel::Result<()> {
    let project = |tenant_id, name: &str| {
        row!(Project {
            tenant_id,
            user_id,
            name
        })
    };
    central(|| async {
        Project::query().delete().await?;
        Project::insert([
            project(1, "Alpha"),
            project(1, "Beta"),
            project(2, "Gamma"),
            project(3, "Delta"),
        ])
        .await
    })
    .await
    .map(drop)
}
