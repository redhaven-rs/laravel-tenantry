# Tenantry

Multi-tenancy for [Laravel for Rust](https://github.com/laravel/rust-framework).

`laravel_tenantry::run` runs work as a tenant, such as the rest of a request. A tenant's data can live in the application's database, in a database of its own, or in both.

- **One database.** Tenant rows share tables and carry a `tenant_id`. A query on a tenant table that doesn't filter on its `tenant_id` fails before it reaches the database.
- **A database for each tenant.** Inside `run`, the tenant's database is the default connection.

Tested with `laravel-rust` 0.1.2 and 0.1.5, on SQLite.

## Installation

```toml
[dependencies]
laravel-tenantry = { path = "../laravel-tenantry" }
```

Register the provider in `src/app.rs`:

```rust
use laravel_tenantry::TenantryServiceProvider;

Application::configure()
    .with_providers(|providers| {
        providers.add(TenantryServiceProvider::new().tenant_table("projects"));
    })
```

## Running work as a tenant

Tenantry doesn't decide who the tenant is. Your application does, usually in a middleware, and then runs the rest of the request as that tenant. A tenant ID is a string or an integer.

```rust
/// Runs the request as the tenant that its subdomain names, such as `acme` in `acme.example.com`.
#[middleware]
pub async fn identify_tenant(request: Request, next: Next) -> laravel::Result<Response> {
    let slug = request.host().split('.').next().unwrap_or_default().to_owned();
    let tenant = Tenant::query().filter(Tenant::slug.eq(slug)).first_or_fail().await?;

    Ok(laravel_tenantry::run(tenant.id, next.run(request)).await)
}
```

Inside `run`, `laravel_tenantry::id::<i64>()?` returns the tenant's ID. Outside `run`, it returns an error.

`laravel_tenantry::central` runs work that spans tenants, such as an admin report. The innermost `run` or `central` decides.

```rust
let total = laravel_tenantry::central(Project::query().count()).await?;
```

The tenant belongs to the future that you give to `run`, so two requests on one thread stay apart. It doesn't follow work into a spawned task. Call `run` again in the task.

## One database

Give each tenant table a `tenant_id` column, and name the table with `tenant_table`. The tenants table itself isn't a tenant table.

### Queries

`laravel_tenantry::scope` returns a condition that matches the rows of the current tenant. Put it behind a function on the model:

```rust
impl Project {
    /// The projects of the tenant that the current work runs as.
    pub fn ours() -> Builder<Project> {
        Project::query().filter(laravel_tenantry::scope(Project::tenant_id))
    }
}

let projects = Project::ours().order_by(Project::id).get().await?;
let project = Project::ours().find_or_fail(id).await?;
```

In `central`, `scope` matches every row. Outside both `run` and `central`, it matches no row.

`scope` reads the tenant when you call it, so build the query inside `run`:

```rust
// The argument runs before `run` does, so `scope` sees no tenant, and the query fails.
run(tenant.id, Project::ours().get()).await;

run(tenant.id, async { Project::ours().get().await }).await;
```

### Relationships

A relationship to a tenant table takes the same condition as its `filter`:

```rust
#[has_many(filter = laravel_tenantry::scope(Project::tenant_id))]
pub projects: HasMany<Project>,
```

### New models

A `creating` hook gives a new model its tenant, so no handler has to. A `tenant_id` in the request's input can't override it.

```rust
#[model(hooks)]
pub struct Project {
    pub id: i64,
    pub tenant_id: i64,
    pub name: String,
}

impl Hooks for Project {
    async fn creating(project: &mut Draft<Self>) -> laravel::Result<()> {
        project.set(Project::tenant_id, laravel_tenantry::id()?);

        Ok(())
    }
}
```

### The guard

`scope` is easy to forget, so Tenantry checks each statement before it reaches the database. A statement on a tenant table must compare `tenant_id` with a value, and an insert must set it. A statement that doesn't fails with a `laravel_tenantry::Error` that names the table and the line of your code.

The guard also passes an update or delete of one row by its `id`, because that is how a model saves and deletes itself. It doesn't check statements in `central`.

Some framework features read a tenant table without a `tenant_id` condition, so the guard stops them: `Project::find`, `fresh`, `refresh`, route model binding of a tenant model, and a tenant model stored in a job. Take the ID instead, and read the model through `scope`:

```rust
pub async fn show(Params(id): Params<i64>) -> laravel::Result<Json<Project>> {
    Ok(Json(Project::ours().find_or_fail(id).await?))
}
```

## A database for each tenant

Describe the databases with `tenant_database`. It takes the migrations that build a tenant's database, and a function from a tenant's ID to its connection.

```rust
TenantryServiceProvider::new().tenant_database(
    laravel::db::migrations!("database/migrations/tenant"),
    |tenant| ConnectionConfig::new(format!("sqlite://storage/tenants/{tenant}.sqlite?mode=rwc")),
)
```

Inside `run`, the default connection is the tenant's database, so `Note::query()` needs no condition. Inside `central`, it is the application's own database. `laravel::task::spawn` keeps the connection of the code that calls it.

`laravel_tenantry::migrate(tenant.id).await?` runs the pending tenant migrations on one tenant's database. Call it when you create a tenant. After you add a tenant migration, run the command for each tenant:

```sh
laravel tenants:migrate acme globex
```

Things to know:

- The ID goes into the connection, so only pass IDs that your application made or checked.
- The database must exist before `migrate` runs. SQLite creates its file when the URL ends in `?mode=rwc`.
- A tenant's connection stays open once `run` has used it. Give it a small `max_connections` when you have many tenants.
- The database cache, queue, and session use the default connection unless you name one. Set `DB_CACHE_CONNECTION`, `DB_QUEUE_CONNECTION`, and `SESSION_CONNECTION` to the application's own connection.

## Queued jobs

A job doesn't get the tenant of the code that dispatches it. Give the job the tenant's ID, and call `run` in `handle`:

```rust
#[derive(Queueable)]
pub struct ArchiveProjects {
    pub tenant_id: i64,
}

#[job]
impl ArchiveProjects {
    async fn handle(self) -> laravel::Result<()> {
        laravel_tenantry::run(self.tenant_id, async {
            Project::ours().update().name("Archived").await?;

            Ok(())
        })
        .await
    }
}
```

A job that runs inline, as the `sync` queue connection does in tests, does inherit the dispatcher's tenant. A job on a worker doesn't. Without its own `run`, such a job passes your tests and fails on the worker.

## Testing

Create tenant data inside `run`, and send requests as the tenant:

```rust
let acme = Tenant::factory().create().await?;
let anvil = run(acme.id, Project::factory().create()).await?;

app.get("/api/projects")
    .header("host", format!("{}.example.test", acme.slug))
    .await
    .assert_ok()
    .assert_json_count(1);
```

The framework's database assertions read the table without a tenant, so run them in `central`:

```rust
central(app.assert_database_count("projects", 1)).await;
```

## Limits

- The guard reads the SQL, not the bound values. It proves that a statement has a `tenant_id` condition, not that the value is the current tenant's. `scope` supplies the right value.
- An update or delete by `id` alone passes the guard. Read the model through `scope` first.
- The guard doesn't see queries that you send through SQLx directly.
- The tenant column is `tenant_id`, and the key column is `id`.
- A tenant's connection is never closed while the application runs.
- Tenantry uses two framework APIs that the framework doesn't document: `DatabaseManager::before_executing` for the guard, and the `Migrator` of `laravel-rust-database` for `migrate`. A framework release can change them.
