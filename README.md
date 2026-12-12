# Tenantry

<img width="1734" height="907" alt="Tenantry architectural identity banner" src="https://github.com/user-attachments/assets/cebb884a-6ab9-4a55-85f8-4a48ee74e723" />

Multi-tenancy for [Laravel for Rust](https://github.com/laravel/rust-framework).

Tenantry finds the tenant of each request and runs the request as that tenant. A tenant's data can live in the application's database, in a database of its own, or in both.

- **One database.** Tenant rows share tables and carry a `tenant_id`. A query on a tenant table that doesn't filter on its `tenant_id` fails before it reaches the database.
- **A database for each tenant.** Inside a tenant, the tenant's database is the default connection. Tenantry creates, migrates, and drops the databases.

It needs `laravel-rust` 0.2. Its tests run on PostgreSQL, MySQL, MariaDB, and SQLite.

## Installation

```toml
[dependencies]
laravel-rust = { version = "0.2", features = ["database-postgres"] }
laravel-tenantry = "0.2"
```

Your application's `laravel-rust` selects the database driver: `database-postgres`, `database-mysql`, or `database-sqlite`. Tenantry uses that driver. Without one, the framework's database crate doesn't compile, and its errors don't name the cause.

Register the provider in `src/app.rs`, and call the methods for the parts that you want:

```rust
use laravel_tenantry::{TenantryServiceProvider, by};

laravel::db::migrations!(fn tenant_migrations = "database/migrations/tenant");

Application::configure()
    .with_providers(|providers| {
        providers.add(
            TenantryServiceProvider::new()
                .identify(by::domain())                 // find the tenant of each request
                .tenant_database(tenant_migrations())   // a database for each tenant
                .tenant_model::<Project>(),             // a shared table with a `tenant_id`
        );
    })
```

With `identify` or `tenant_database`, Tenantry adds the `tenants` and `domains` tables to the application's migrations. Run `laravel migrate` once.

An application that calls only `tenant_model` or `tenant_table` gets no tables, no middleware, and no commands. It names the tenant itself, with `run`.

## Running work as a tenant

`run` takes a tenant ID and a closure, and runs the closure's work as that tenant. `central` runs work that spans tenants, such as an admin report. The innermost `run` or `central` decides.

```rust
use laravel_tenantry::{TenantId, central, run};

let acme: TenantId = "acme".parse()?;
let projects = run(&acme, || Project::ours().get()).await?;
let total = central(|| Project::query().count()).await?;
```

A tenant ID is a `TenantId`. It has 1 to 63 letters, digits, `-`, or `_`, because it names a database. `parse` checks the text once, and returns `Error::InvalidId` for any other text. An integer is always an ID, so `run(7, ..)` needs no `parse`. Each function that takes an ID takes a `TenantId` or an integer, and `Tenant::id` and the events hold a `TenantId`.

Inside a tenant:

- `laravel_tenantry::id::<String>()?` returns the tenant's ID. `id::<i64>()?` parses it.
- `laravel_tenantry::tenant().await?` returns the tenant's row: its `id`, its `data`, and its `domains`.

Outside a tenant, both return an error.

The tenant belongs to the work that you give to `run`, so two requests on one thread stay apart. `laravel::task::spawn` keeps the tenant's database, but loses the tenant's ID. `laravel_tenantry::spawn` keeps both.

## Finding the tenant of a request

`identify` adds one middleware to the `web` and `api` groups. Call it once for each resolver. The resolvers run in the order of the calls, and the first one that finds a tenant wins.

| Resolver | Reads |
| --- | --- |
| `by::domain()` | The host, such as `acme.example.com`. The `domains` table holds the host. |
| `by::subdomain()` | The first label of a host one level below a central domain, such as `acme`. The `domains` table holds the label. |
| `by::domain_or_subdomain()` | The label for a host below a central domain. The host for any other host. |
| `by::path()` | The route parameter `tenant`, as in `/{tenant}/projects`. |
| `by::route(name)` | The route parameter `name`, in the path or the domain of the route. |
| `by::request_data()` | The header `X-Tenant`, then the query parameter `tenant`, then the cookie `tenant`. |
| `by::header(name)`, `by::query(name)`, `by::cookie(name)` | One of those, with your name. |
| `by::origin()` | The host of the `Origin` header. |

The host resolvers match a domain. The others read a tenant ID.

- A request that names a tenant that doesn't exist gets a 404.
- A request that names no tenant runs in `central`.
- The central domains serve the application itself. They are the host of `APP_URL`, or the hosts in `CENTRAL_DOMAINS`, with commas between them.
- An entry of `CENTRAL_DOMAINS` is a host, or a host and a port, such as `localhost:8000` or `[::1]:8000`. Tenantry keeps the host only.
- Any other entry stops the boot, such as a URL, a path, or a space. A setting that names no host also stops the boot.

Put `require_tenant` on the routes of the tenants, and `require_central` on the routes of the application itself. Each one answers the other kind of request with a 404.

```rust
use laravel_tenantry::require_tenant;

route.middleware(require_tenant).group(|route| {
    route.get("/dashboard", dashboard::show);
});
```

For any other way, write a resolver:

```rust
use laravel_tenantry::{Resolver, Tenant, TenantId, tenants};

struct ByApiKey;

impl Resolver for ByApiKey {
    async fn resolve(&self, request: &Request) -> laravel::Result<Option<Tenant>> {
        let Some((tenant, _secret)) = request.header("x-api-key").and_then(|key| key.split_once('.')) else {
            return Ok(None);
        };

        tenants::find_or_fail(tenant.parse::<TenantId>()?).await.map(Some)
    }
}
```

Things to know:

- The client chooses a header, a query parameter, a cookie, and the `Origin` header. Check that your user belongs to the tenant.
- With a host resolver, the application trusts every host. A host without a tenant gets a 404.
- `by::cookie` reads the cookie before the framework decrypts it. Keep that cookie out of encryption with `EncryptCookies::except`.
- With `by::path`, each handler under `/{tenant}` still receives the `tenant` parameter, and each URL that you build needs it.
- A session stays with the tenant that started it. On another tenant, it starts again empty, so its user is a guest there. When you add Tenantry to a running application, each session that exists is logged out once.

## The tenants

`laravel_tenantry::tenants` reads and writes the `tenants` and `domains` tables. They are always in the application's own database.

```rust
use laravel_tenantry::{TenantId, tenants};

let id: TenantId = "acme".parse()?;
let acme = tenants::create()
    .id(&id)
    .domain("acme.example.com")
    .data(json!({ "name": "Acme", "plan": "pro" }))
    .await?;

let name: Option<String> = acme.get("name");

tenants::all().await?;
tenants::find(&id).await?;                       // Option<Tenant>
tenants::find_or_fail(&id).await?;               // a 404 without the tenant
tenants::for_domain("acme.example.com").await?;  // Option<Tenant>

tenants::add_domain(&id, "shop.acme.com").await?;
tenants::remove_domain(&id, "acme.example.com").await?;
tenants::update(&id, |data| data["plan"] = json!("pro")).await?;

tenants::delete(&id).await?;
```

Without `.id`, the tenant gets a new UUID as its ID, and `create` returns it in `Tenant::id`:

```rust
let tenant = tenants::create().domain("acme.example.com").await?;
```

Choose the ID only when you must, such as for the key of a team that your application already has. The examples here use `acme` because it is short. An ID that you choose can be the ID of a tenant that you deleted. The new tenant then gets what stays of the old one in a store that the tenants share: its cache values until they expire, and its sessions. No two tenants get the same UUID.

`data` is a JSON column for what your application keeps about a tenant. The framework has one configuration for the application, so keep a tenant's own settings here.

With a tenant database, `create` also creates the database and migrates it. `delete` also drops the database.

`delete` also deletes the tenant's directory, `tenants/<id>`, from each disk. [`path`](#cache-redis-files-and-urls) puts a tenant's files there.

`delete` takes the tenant down first, so no request writes to a tenant that loses its database. It removes the tenant's row last. When the database can't be dropped, or a disk can't delete the directory, `delete` returns the error and the tenant stays, down. So no new tenant gets the ID while the old database or an old file exists. Correct the cause and call `delete` again. When the database couldn't be dropped, nothing is gone yet, and `tenants::up` brings the tenant back. After a disk fails, the database is gone. `tenants:migrate` builds it again, empty, until the second `delete` drops it.

`create` builds the database first, and writes the tenant's rows last. Things to know:

- A `create` that fails, or that ends before its end, keeps no tenant. A `create` without `.id` that fails also drops the database that it made, because no other work can have that UUID. With `.id`, the database can stay, with some of the migrations, and the next `create` of the same ID completes it. A database also stays when the `create` ends before its end, or when the server is away for the drop too. What its listeners did also stays, such as a job that they dispatched.
- No other work sees the tenant before its tables exist. A request, a `delete`, or a `migrate` for it gets "the tenant doesn't exist" until then. Only `run` with the same ID, in the same process, reaches the database during the build.
- The work that builds the tenant runs as the tenant. So a `TenantEntered` listener reads it with `laravel_tenantry::tenant()`, and can call `migrate` for it. The `tenants` table doesn't have it yet: `tenants::find` returns nothing, `tenants::add_domain` gets "the tenant doesn't exist", and a central row can't refer to it. Do that work in a `TenantCreated` listener.
- One `create` runs at a time in a process, and the others wait. So a second `create` of the same ID gets "the tenant already exists".
- A lock for the tenant's database lets one process migrate it at a time. So when two processes create the same ID at the same moment, the second one waits, runs no migration, and gets "the tenant already exists". Two `tenants:migrate` commands are safe for the same reason. A SQLite database in memory has no such lock, because one process owns it.
- On PostgreSQL, 0.1 took its lock inside the tenant's database, and 0.2 takes it on the server's `postgres` database. So during a rolling deploy from 0.1, 0.2 takes the lock of 0.1 too, and a process of each version never migrates one tenant at the same moment. 0.3 stops taking the lock of 0.1. So deploy 0.2 to each process before 0.3. A `delete` during the deploy can still leave a database: a `migrate` of 0.1 that read the tenant before the `delete` builds the database again. So delete a tenant after the deploy.

`create` dispatches `TenantCreated`, and `delete` dispatches `TenantDeleted`. `update`, `add_domain`, and `remove_domain` dispatch `TenantUpdated`. `update` gives your closure the tenant's `data` in a transaction that locks the row, so two changes at the same time both stay. Write a listener to give a new tenant its first user or its default data:

```rust
#[listener]
pub async fn add_the_first_user(event: Event<TenantCreated>) -> laravel::Result<()> {
    run(&event.tenant.id, || User::factory().create()).await?;

    Ok(())
}
```

Things to know:

- A central domain can't serve a tenant, so `create` and `add_domain` refuse it.
- A domain is a host name: labels of letters, digits, `-`, and `_`, with a `.` between them. A label has 1 to 63 characters, and a domain has 253 at most.
- `create` and `add_domain` refuse any other text, such as a port, a space, or an empty label. They store the domain in lower case, without the one dot that can end a full name.
- An earlier version stored a domain as it was written. A row with upper case or a dot at its end serves no request. Remove it with `remove_domain`, which also takes the text as the row holds it, and add the domain again. One call removes one row.
- `remove_domain` returns an error when the domain doesn't serve the tenant.
- `remove_domain` can remove a tenant's last domain, because a header or a path can still identify the tenant.
- When a listener fails, the function returns the listener's error. The change stays.

`run` dispatches `TenantEntered` before its work and `TenantLeft` after it. Each event has the tenant's `id`, and its listeners run as the tenant. Things to know:

- Each request of a tenant dispatches both events, so keep the listeners fast.
- A listener that fails is reported, and the work still runs. A listener that panics gives the request a 500, as it does for each event of the framework.
- A `run` inside work that already runs as the same tenant dispatches no event.
- Work can end before its end: it panics, or the client closes the request. `TenantLeft` is still dispatched then, and its listeners run in a task of their own.
- A tenant's migrations run as the tenant, so `tenants::create`, `migrate`, and `tenants:migrate` dispatch both events. A `TenantEntered` listener can then run before the tenant's tables exist.
- A listener can call `migrate` or `tenants::create`. A migration can't: one tenant's migrations run at a time, so that call returns an error.
- Call them in the listener itself, and not in a task that the listener spawns and awaits. During a `create`, such a task waits for the `create`, and the `create` waits for the task.
- The `TenantLeft` listeners of work that ends before its end are background work, so a graceful shutdown waits for them.
- After a shutdown starts, the framework admits no new background work. So when work ends early during a shutdown, its `TenantLeft` listeners can stop at any point, or fail. Don't keep work that must happen in a `TenantLeft` listener.

### Maintenance

`tenants::down` takes one tenant down for maintenance. Each request for that tenant then gets a 503. `tenants::up` brings the tenant back.

```rust
tenants::down(&acme.id).await?;
tenants::up(&acme.id).await?;
```

`run` still works for a tenant that is down. So a job or a command can migrate or repair the tenant in that time. `Tenant::down` holds the state.

## Impersonation

A user of the central application can log in as a user of a tenant, without that user's password. The central application makes a token and sends its user to the tenant. The tenant trades the token for the user to log in.

```rust
use laravel_tenantry::{TenantId, impersonation, tenants};

/// On the central application: send the admin to the tenant, as the user.
pub async fn store(Params((tenant, user_id)): Params<(String, i64)>) -> laravel::Result<Redirect> {
    let tenant: TenantId = tenant.parse()?;
    let token = impersonation::start(&tenant, user_id, "/dashboard").await?;
    let tenant = tenants::find_or_fail(tenant).await?;

    Ok(Redirect::to(tenant.url(&format!("/impersonate/{token}")).unwrap_or_default()))
}

/// On the tenant: log the user in.
pub async fn show(Params(token): Params<String>, auth: Auth<User>) -> laravel::Result<Redirect> {
    let impersonation = impersonation::finish(&token).await?;
    let user = User::find_or_fail(impersonation.user_id.parse::<i64>()?).await?;
    auth.login(&user).await?;

    Ok(Redirect::to(impersonation.redirect))
}
```

A token works once, for 60 seconds, and only on the tenant that it was made for. Any other use gets a 403. Tenantry doesn't check who may impersonate, so protect the route that calls `start`.

## One database

Give each tenant table a `tenant_id` column. Put `#[laravel_tenantry::tenant_model]` above the `#[model]` of its model:

```rust
use laravel::model::model;

#[laravel_tenantry::tenant_model]
#[model]
pub struct Project {
    pub id: i64,
    pub tenant_id: i64,
    pub name: String,
}
```

Name the model with `tenant_model`. Its table becomes a tenant table, with the model's tenant column and key. The `tenants` table itself isn't a tenant table.

```rust
use laravel_tenantry::TenantryServiceProvider;

TenantryServiceProvider::new().tenant_model::<Project>();
```

A model can name its own tenant column with `#[laravel_tenantry::tenant_model(column = team_id)]`. Its key column is the field that the model marks with `#[key]`.

A table without a tenant model takes `tenant_table`, with the same names:

```rust
use laravel_tenantry::{TenantTable, TenantryServiceProvider};

TenantryServiceProvider::new()
    .tenant_table("projects")
    .tenant_table(TenantTable::new("documents").column("team_id").key("uuid"));
```

The rest of this section uses `tenant_id` and `id`. For such a table, read them as the names that it gave.

### Queries

`Project::ours()` is the model's query, with the condition of the current tenant. It comes from the trait `laravel_tenantry::TenantModel`, so `use` it:

```rust
use laravel_tenantry::TenantModel;

let projects = Project::ours().order_by(Project::id).get().await?;
let project = Project::ours().find_or_fail(id).await?;
```

`Project::scope()` is the condition alone, for another query. `laravel_tenantry::scope(Project::tenant_id)` is the same condition, for a model that isn't a tenant model.

In `central`, the condition matches every row. Outside both `run` and `central`, it matches no row.

`ours` and `scope` read the tenant when you call them. `run` calls its closure inside the tenant, so build the query in the closure:

```rust
run(&tenant.id, || Project::ours().get()).await?;

// This query was built before `run`, so `ours` saw no tenant, and the query fails.
let query = Project::ours();
run(&tenant.id, || query.get()).await?;
```

A query built before `run` has no `tenant_id` condition, so the guard stops it with `Error::Unscoped`. The error names that cause, and says to build the query in the closure of `run`.

A query built in one tenant and run in another reads the rows of the first tenant. The guard can't see it. See the framework limits.

### Relationships

A relationship to a tenant model takes the same condition as its `filter`:

```rust
#[has_many(filter = Project::scope())]
pub projects: HasMany<Project>,
```

`&` adds a condition of your own to the tenant's condition:

```rust
#[has_many(filter = Project::scope() & Project::name.ne("Archived"))]
pub active_projects: HasMany<Project>,
```

On a tenant model, `#[laravel_tenantry::tenant_model]` checks each relationship when the application compiles. A relationship to a tenant model needs `filter = Project::scope()`. Without it, the model doesn't compile, and the error names the relationship and the filter. A filter of another type doesn't compile either, such as `laravel_tenantry::scope(Project::tenant_id)`. A relationship to a model that isn't a tenant model needs no filter.

The check doesn't write the filter, and it runs nothing. The filter stays in the attribute, where the query is built.

It checks `has_one`, `has_many`, `belongs_to`, `belongs_to_many`, `morph_one`, `morph_many`, `morph_to_many`, and `morphed_by_many`. A through relationship reads the tenant model's rows through the intermediate model's relationship. That relationship takes the filter, and the intermediate model's attribute checks it. The guard checks the rest when they run: a `morph_to`, and each relationship of a model that isn't a tenant model.

### New models

`#[laravel_tenantry::tenant_model]` gives the model a `creating` hook that sets `tenant_id` to the current tenant's ID, so no handler has to. A `tenant_id` in the request's input can't override it. In `central`, and outside a tenant, the create fails with `Error::NoTenant`.

The attribute adds `hooks` to `#[model]`. So `create!` checks the model's other columns when it runs, not when it compiles.

A model with `#[model(hooks)]` keeps its own `impl Hooks`. Mark it with `#[laravel_tenantry::hooks]`, which sets `tenant_id` first in `creating`. Without the mark, the model doesn't compile.

```rust
#[laravel_tenantry::tenant_model]
#[model(hooks)]
pub struct Project {
    pub id: i64,
    pub tenant_id: i64,
    pub name: String,
}

#[laravel_tenantry::hooks]
impl Hooks for Project {
    async fn creating(project: &mut Draft<Self>) -> laravel::Result<()> {
        // `tenant_id` is set here.
        Ok(())
    }
}
```

### The guard

`scope` is easy to forget, so Tenantry checks each statement before it reaches the database. A statement on a tenant table must compare `tenant_id` with a value, and an insert must set it. A statement that doesn't fails with a `laravel_tenantry::Error` that names the table and the line of your code.

The guard also passes an update or delete of one row by its `id`, because that is how a model saves and deletes itself. It doesn't check statements in `central`.

MySQL returns no inserted row, so there the framework reads a new model back by its `id`. The guard passes that read: a read of one row by its `id`, from the place in your code that inserted into the table.

Some framework features read a tenant table by `id` alone, so the guard stops them: `Project::find`, `find_or_fail`, `fresh`, `refresh`, route model binding of a tenant model, and a tenant model stored in a job. Each has a way through `ours`:

- In place of `Project::find(id)`, call `Project::ours().find(id)`. `find_or_fail` is the same.
- In place of `fresh` and `refresh`, read the model again: `Project::ours().find(project.id)`.
- A handler takes `laravel_tenantry::Ours<Project>` in place of `Project`.
- A job carries the model's ID, and reads the model in `handle`. See "Queued jobs".

`Ours` finds the project by its route key, among the projects of the request's tenant. A project of another tenant is a 404. `Ours` dereferences to the project, and `into_inner` takes it out:

```rust
use laravel_tenantry::Ours;

// GET /projects/{project}
pub async fn show(project: Ours<Project>) -> Json<Project> {
    Json(project.into_inner())
}
```

In `central`, `Ours` fails with `Error::NoTenant`. So put `require_tenant` on its routes.

`Ours` finds a model by its own parameter alone. A parameter that names a field, as `{project:slug}` does, fails the request. With `scope_bindings`, `Ours` doesn't check the parameter before it.

On such routes, take `Project` under a parent that isn't a tenant model, as in `/users/{user}/projects/{project:slug}`. The framework finds the project through `User::projects`, and that relationship's `filter = Project::scope()` holds the tenant's condition. Without that filter, or without a parent, the guard stops the read.

## A database for each tenant

`tenant_database` takes the migrations that build a tenant's database. Keep them in a folder of their own, apart from the application's migrations.

```rust
laravel::db::migrations!(fn tenant_migrations = "database/migrations/tenant");

TenantryServiceProvider::new().tenant_database(tenant_migrations())
```

Inside a tenant, the default connection is the tenant's database, so `Note::query()` needs no condition. Inside `central`, it is the application's own database.

A tenant uses the application's own connection, with the database `tenant_` and its ID, such as `tenant_acme`. `TENANT_DATABASE_PREFIX` replaces `tenant_`. The application's connection must be a URL, as `DATABASE_URL` is. With SQLite, a tenant gets the file `tenant_acme.sqlite` beside the application's file. `delete` drops the tables and keeps the file, because another process can hold a connection to it.

The name of the database must fit the server: 63 bytes on PostgreSQL, and 64 characters on MySQL and MariaDB. So with the prefix `tenant_`, an ID has 56 characters at most on PostgreSQL. `create` returns an error for a longer name, and keeps no tenant.

For a database on another server, or with its own credentials, give the connection yourself:

```rust
TenantryServiceProvider::new()
    .tenant_database(tenant_migrations())
    .tenant_connection(|tenant| {
        let host: String = tenant.get("database_host").unwrap_or("db".to_owned());
        ConnectionConfig::new(format!("postgres://app@{host}/tenant_{}", tenant.id))
    })
```

Things to know:

- An unused connection to a tenant's database closes 60 to 120 seconds after its last use. A connection from `tenant_connection` keeps its own `idle_timeout`.
- The queue's jobs, its failed jobs, its batches, and the workflow runs stay in the application's database. Set `DB_QUEUE_CONNECTION` and its siblings only for another choice.
- Tenantry reads the default connection before your `with_config` runs. If you change the default connection there, also name the queue's connection there.
- Sessions, the database cache, and the feature flags follow the default connection, so each tenant keeps its own. Their tables belong in the tenant migrations and in the application's migrations.
- Only a tenant in the `tenants` table gets a connection. `run` with any other ID opens no connection, and each query of its work fails. `laravel_tenantry::migrate` is the exception: it builds the database of the ID that you give it.
- One process opens as many connections to a tenant's database as to the application's own. `TENANT_DATABASE_MAX_CONNECTIONS` gives another number, 1 or more. It doesn't change a connection from `tenant_connection`. An unused connection closes after 60 seconds.
- A process keeps a tenant's connection until it ends. After you change what `tenant_connection` reads, restart each server. When one process deletes a tenant, the other processes keep the connection, and its queries fail.

## Commands

```sh
laravel tenants:list
laravel tenants:migrate                # every tenant
laravel tenants:migrate acme globex
laravel tenants:seed                   # the default seeder, as every tenant
laravel tenants:seed demo --tenants=acme,globex
laravel tenants:down acme              # each request for the tenant gets a 503
laravel tenants:up acme
```

`tenants:migrate` runs the pending tenant migrations. Run it after you add a tenant migration. It also creates a database that is missing. `laravel_tenantry::migrate(id).await?` does the same for one tenant from your code. It returns an error for an ID that names no tenant.

A tenant that fails doesn't stop the others. The command then names the tenants that failed, and exits with 1. In production, `tenants:seed` asks first, unless you pass `--force`.

Without an ID, `tenants:down` and `tenants:up` change every tenant.

## Cache, Redis, files, and URLs

The framework's cache, Redis connections, disks, and URL builder don't know about tenants. These helpers keep a tenant's values apart. Outside a tenant, `key` and `path` return their argument.

```rust
use laravel_tenantry::{key, path, tenant};

cache::put(&key("greeting"), "hello", 10.minutes()).await?;   // "tenant:acme:greeting"
redis::incr(key("visits"), 1).await?;                         // "tenant:acme:visits"
photo.store(path("photos")).await?;                           // "tenants/acme/photos"

// In a job or a command, `route!` builds from `APP_URL`, which no tenant serves.
let link = route!(invoices::show, invoice.id)?;
let link = tenant().await?.url(&link);                        // Some("https://acme.example.com/invoices/5")
```

`Tenant::url` puts a path, or a URL of the application, on the tenant's first domain. It keeps the scheme and the port of `APP_URL`. It returns `None` for a tenant without a domain.

`tenants::delete` deletes the directory that `path` uses, so keep each file of a tenant under `path`. It can't remove a tenant's `key` values from a shared store, because the framework's cache has no removal by prefix. Those values stay until they expire, and a new tenant with the same ID reads them. So give each value an expiry, and don't use the ID of a deleted tenant again while its values live.

Use `key` for each value in a store that the tenants share: a cache entry, a Redis key, a lock, or a rate limiter's key. The cache and the sessions in a tenant's own database need no `key`.

The framework's `Throttle` middleware counts a client by user ID or by IP address only. In a shared store, the user `1` of two tenants then shares one count. `laravel_tenantry::throttle` counts each tenant apart:

```rust
route
    .post("/uploads", uploads::store)
    .middleware(laravel_tenantry::throttle("uploads", Throttle::per_minute(60)));
```

A throttle in the global middleware runs before identification, so it can't count each tenant apart.

A mail view of the framework links its header to `APP_URL`, which no tenant serves. Give the view the tenant's URL, and replace the `header` block:

```html
{% block header %}{{ mail.header(app_name, home, logo=mail_logo) }}{% endblock %}
```

Here `home` is a field of the mailable that holds `tenant().await?.url("")`.

## Broadcast channels

One broadcast server carries the channels of every tenant. A channel named `orders.5` is the same channel for each tenant. So put the tenant in the name of each channel of a tenant.

An event names its channels from its fields. Give it the tenant's ID:

```rust
#[derive(Event)]
#[event(broadcast(private = "tenants.{tenant_id}.orders.{order_id}"))]
pub struct OrderShipped {
    pub tenant_id: String,
    pub order_id: i64,
}

OrderShipped { tenant_id: laravel_tenantry::id()?, order_id }.dispatch().await?;
```

`channel` builds the same name for a one-off broadcast, or for the browser:

```rust
use laravel_tenantry::channel;

broadcast::private(channel(format!("exports.{export_id}")))   // "tenants.acme.exports.9"
    .send("export.progress", json!({ "percent": 75 }))
    .await?;
```

Register the channel with a `{tenant}` parameter, and check it with `is` in the callback:

```rust
pub fn routes(channel: &mut Channels) {
    channel.private("tenants.{tenant}.orders.{order}", order);
}

async fn order(Params((tenant, order)): Params<(String, i64)>, user: Authenticated<User>) -> laravel::Result<bool> {
    Ok(laravel_tenantry::is(&tenant) && Order::query().filter(Order::id.eq(order) & Order::user_id.eq(user.id)).exists().await?)
}
```

`is` tells whether the request runs as that tenant. Without the check, a user of one tenant can subscribe to another tenant's channel when the IDs match. The authorization request is in the `web` group, so Tenantry identifies its tenant as it does for any request.

## Queued jobs

A job doesn't get the tenant of the code that dispatches it. Give the job the tenant's ID, and name the `in_tenant` middleware. `handle` then runs as the tenant:

```rust
#[derive(Queueable)]
pub struct ArchiveProjects {
    pub tenant_id: laravel_tenantry::TenantId,
}

#[job]
impl ArchiveProjects {
    fn middleware(&self) -> impl IntoMiddleware {
        laravel_tenantry::in_tenant(self.tenant_id.clone())
    }

    async fn handle(self) -> laravel::Result<()> {
        Project::ours().update().name("Archived").await?;

        Ok(())
    }
}

ArchiveProjects { tenant_id: laravel_tenantry::id()? }.dispatch().await?;
```

Things to know:

- A job that runs inline, as the `sync` queue connection does in tests, does inherit the dispatcher's tenant. A job on a worker doesn't. Without the middleware, such a job passes your tests and fails on the worker.
- The worker reads a model in a field of the job before the middleware runs. Carry the ID of a tenant's model, and read the model in `handle`.
- The `failed` function of a job runs with no tenant. Call `laravel_tenantry::run` there.

Tenantry doesn't carry the tenant for you. The framework copies the context values of a request into each job, but one request has one set of values. Two tenants that run at the same time in one request, such as with `join!`, would share it, and a job could get the wrong tenant.

## Testing

Create a tenant, create its data inside `run`, and send requests to its domain:

```rust
let acme: TenantId = "acme".parse()?;
tenants::create().id(&acme).domain("acme.test").await?;
let anvil = run(&acme, || Project::factory().create()).await?;

app.get("http://acme.test/api/projects")
    .await
    .assert_ok()
    .assert_json_count(1);
```

With a tenant database, each running test gets its own copy of a tenant's database, as it does of the application's database. The framework numbers its copies, such as `portal_2`, and the tenant's copy gets the same number: `tenant_acme_2`. A database that a `tenant_connection` URL names gets the number too. So tests run in parallel.

`create` builds a copy once, and it stays between test runs. So choose the ID in a test on a server: a new UUID gets a new database in each run. Each test's rows are rolled back, as they are in the application's database. `delete` doesn't drop a database in the `testing` environment. The number makes the name 2 or more characters longer, so keep the IDs in a test short. Give the test databases a prefix of their own, such as `TENANT_DATABASE_PREFIX=test_tenant_`.

On MariaDB 11.6.2 or later, turn off `innodb_snapshot_isolation` on the test server. With it on, which is the default, the framework's `refresh_database` stops some tests with "Record has changed since last read in table 'refreshed_database'". See the framework limits.

`delete` does delete the tenant's directory in a test. Without a fake, that is the directory on the real disk, which your development tenants use too. So fake each disk in a test that deletes a tenant:

```rust
storage::fake("local")?;
storage::fake("public")?;

tenants::delete(&acme).await?;
```

Point a database assertion at the tenant's connection, which is `tenant_` and the ID:

```rust
app.assert_database_count("notes", 1).connection("tenant_acme").await;
```

With one database, run a database assertion on a tenant table in `central`. The framework's assertions read the whole table, with no `tenant_id` condition. So the guard stops them outside `central`, and in `run` too. In `central`, the count spans tenants:

```rust
central(|| app.assert_database_count("projects", 1)).await;
```

### Tenantry's own tests

`cargo test` runs Tenantry's tests on SQLite, in memory. `TENANTRY_TEST_DATABASE` names a database on a server instead:

```sh
TENANTRY_TEST_DATABASE=postgres://postgres:secret@127.0.0.1:5432/tenantry cargo test
TENANTRY_TEST_DATABASE=mysql://root:secret@127.0.0.1:3306/tenantry cargo test
TENANTRY_TEST_DATABASE=mariadb://root:secret@127.0.0.1:3307/tenantry cargo test
```

The account must be able to create databases. The tests create copies of `tenantry`, and databases with the prefix `tenant_` or `tenantry_`.

An application in a test never commits, has one connection to each database, and keeps a tenant's database when it deletes the tenant. So `tests/production.rs` runs its applications in the `production` environment. Each of its tests has databases of its own: `tenantry_<test>` and the tenant databases with that prefix. Without `TENANTRY_TEST_DATABASE`, they are SQLite files in Cargo's temporary directory. It has three kinds of tests:

- **Work at the same moment.** Creates, deletes, and changes of one tenant, and a `delete` while a second set of connections uses the tenant's database.
- **Outages.** For each statement that `create`, `delete`, and `tenants:migrate` send, a test stops that statement, and then that statement and each later one. After each outage, no part of a tenant stays, and the same call works. The test stops a statement before it reaches the database. It doesn't end a connection or a server.
- **Load.** Requests for 6 tenants at the same moment, while other tenants come and go. Each answer must be the tenant's own. `TENANTRY_LOAD_SECONDS` sets how long the load runs, and 2 seconds is the default:

```sh
TENANTRY_LOAD_SECONDS=3600 cargo test --test production many_tenants -- --nocapture
```

One test waits up to 130 seconds for an unused connection to close. It runs only when you ask: `cargo test --test production -- --ignored`.

## Limits

- The guard reads the SQL, not the bound values. It proves that a statement has a `tenant_id` condition, not that the value is the current tenant's. `scope` supplies the right value.
- An update or delete by `id` alone passes the guard. Read the model through `scope` first.
- On MySQL, the guard knows the read of a new model only by its place in your code: the line and column of the insert.
- The guard doesn't see queries that you send through SQLx directly.
- One-database mode still needs a filter and a `central` wrapper by hand. The framework has no model-wide scopes, so each query names its condition. [`ROADMAP.md`](ROADMAP.md) says which parts Tenantry will write, and which parts stay yours.
- A deleted tenant's values in a shared cache store or in Redis stay until they expire. See the framework limits.
- MySQL and MariaDB commit each schema statement on its own. When a tenant migration stops after it made a table, and before the framework records the migration, each later run fails with "Table already exists". A `create` without `.id` drops that database, so call `create` again. With `.id`, drop the tenant's database first. For a tenant with data, remove what the migration made, and run `tenants:migrate` again. PostgreSQL and SQLite undo the whole migration.

### Framework limits

Tenantry can't close these gaps. Each one needs a change in the framework.

| What is missing in the framework | Result |
| --- | --- |
| A `database` feature that compiles without a driver. | Tenantry alone builds only with one of its driver features. In an application, the application's `laravel-rust` gives the driver. |
| A hook around every job, or at dispatch. A context value that belongs to one task, not to the whole request. | A job carries its tenant ID and names the `in_tenant` middleware. |
| A cache prefix or a disk root that can change for each request. A key prefix on a Redis connection. A way for a package to wrap a built-in cache store: `CacheManager` gives out a `Repository`, which hides the store. | You call `key` and `path` yourself. `throttle` does it for a route's rate limit. |
| A cache that removes the values of one prefix, or cache tags. The cache has `forget` for one key and `flush` for the whole store. | `tenants::delete` leaves the tenant's `key` values in a shared store. A new tenant with the same ID reads them until they expire. |
| A hook that names the channels of a broadcast. | You put the tenant in each channel name, and check it with `is`. |
| Configuration that can change for each request. The configuration is one value for the application. | No configuration for each tenant. Read a tenant's values with `tenant().await?.get("key")`, and pass them on. |
| A URL root outside a request other than `APP_URL`. | You call `Tenant::url` in jobs and commands. |
| A session store that deletes a user's other sessions for one tenant only. A package can add a session driver, but it can't wrap the built-in `database` driver. | With one shared `sessions` table and the same user ID in two tenants, a password change in one tenant logs out the other. Sessions in the tenant's database are safe. |
| Migrations that roll back. | No `tenants:rollback`. |
| A way for a package to run another command in-process. | No `tenants:run`. Use `tenants:migrate` and `tenants:seed`. |
| Background work that a shutdown still admits after it starts, and pools that stay open for it. `laravel::task::background` admits none then. | When a request ends early during a shutdown, or the shutdown cuts it off, its `TenantLeft` listeners can fail, or not finish. |
| A migrator that locks across processes. | Tenantry takes a lock of its own for the tenant's database: an advisory lock on PostgreSQL, `GET_LOCK` on MySQL and MariaDB, and a lock on the file `<database>-tenantry` beside a SQLite file. |
| A `refresh_database` that works with MariaDB's `innodb_snapshot_isolation`, which is on from MariaDB 11.6.2. MariaDB stops the delete in the framework's `refreshed_database` table with error 1020. | Some tests fail when the application boots. Turn the setting off on the test server: `SET GLOBAL innodb_snapshot_isolation = OFF`. |
| The name of a test's copy of the database. | Tenantry asks the database for its name, with one query for each tenant in each test. |
| A host of `None` for a `Host` header that isn't a host. `Request::host` gives `localhost` then. | Such a request equals a request for `localhost`. Keep `localhost` a central domain, or give it to no tenant. |
| The bound values of a builder query in the statement hook. `QueryInfo` shows a value only when the query binds it with `bind_visible`. | The guard can't tell which tenant a condition names. A query built in one tenant and run in another reads the rows of the first tenant. |
| A `--path` for `make:migration`. | Move a new tenant migration into the tenant folder by hand. |
| A public migrator, seeder registry, and statement hook. | Tenantry uses `laravel-rust-database`'s `Migrator`, the hidden seeder registry, and `DatabaseManager::before_executing`. A framework release can change them. |
