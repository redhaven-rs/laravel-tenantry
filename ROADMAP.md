# Roadmap: one-database mode

This file records the gaps in one-database mode that are still open, so that the work can start when the framework is ready. The gap numbers are from the test application's report, `TENANTRY_GAPS.md`.

In one-database mode, tenant rows share tables and carry a `tenant_id`. The application names those tables with `tenant_table`. Today the application writes four things by hand for each tenant model. The guard in `src/guard.rs` stops a statement that forgets one of them, but it can't write them.

## What the framework must add

**Model-wide scopes.** A model declares a filter that the framework adds to every query of that model. A proposal for the framework looks like this:

```rust
#[model(scope)]
pub struct Project {
    pub id: i64,
    pub tenant_id: i64,
    pub name: String,
}

impl Scope for Project {
    fn scope(query: Builder<Self>) -> Builder<Self> {
        query.filter(Project::tenant_id.eq(current_tenant_id()))
    }
}
```

Almost every model query starts in `__query::<M>()` of `laravel-rust-database`. `query`, `all`, `find`, `find_or_fail`, `find_many`, `first_where`, the relationship queries, the eager loads, and `destroy` all pass through it. So one filter there covers them all.

Two questions are open in that proposal, and both matter to Tenantry:

1. **How does central code turn the scope off?** Tenantry needs `central` to do it.
2. **What happens when the scope has no value?** A query outside both `run` and `central` has no tenant. `__query` returns a builder, not a `Result`. The scope must be able to fail when the query runs.

## The gaps

| Gap | What the application writes today | Needs |
| --- | --- | --- |
| GAP-23 | A `creating` hook on each tenant model that sets `tenant_id`. | Framework |
| GAP-24 | Each query is built inside `run`, because `scope` reads the tenant when it is called. | Framework |
| GAP-25 | `filter = laravel_tenantry::scope(..)` on each relationship to a tenant table. | Framework |
| GAP-26 | The ID in place of `find`, `fresh`, `refresh`, route model binding, and a tenant model in a job. | Framework |
| GAP-27 | `central(..)` around each database assertion in a test. | Not decided |
| GAP-28 | Nothing: the columns must be named `tenant_id` and `id`. | Tenantry only |

### GAP-23: a hook on each model sets `tenant_id`

- **Today.** Each tenant model has `impl Hooks` with a `creating` function that calls `laravel_tenantry::id()`. A model without it fails at insert, because the guard stops an insert without a `tenant_id`.
- **Why Tenantry can't close it.** A model has one `impl Hooks`, and the application owns it. A package can't add a second one.
- **Needs.** A scope that also gives a new model its default value, or hooks that a package can add to a model.
- **Plan.** One marker on the model, such as `#[model(scope)]` with `impl Scope` from a Tenantry macro. It gives the model the filter and the `tenant_id` of a new row.
- **Done when.** `create!(Project { name: "Delta" })` inside `run(2, ..)` saves `tenant_id` 2, and the model has no hook of its own.

### GAP-24: a query built outside `run` has no tenant

- **Today.** `scope` reads the tenant when the application calls it. `run` takes a closure, so the usual query is built inside the tenant. A query that is built in one place and awaited in another still gets the tenant of the first place.
- **Related limit.** The guard reads the SQL, not the bound values. It can't see that a query carries another tenant's ID.
- **Needs.** A scope that the framework applies when the query runs, not when it is built. This is open question 2 above.
- **Plan.** Tenantry's scope reads the tenant at that time. `scope` stays for `db::table` queries, which model scopes don't cover.
- **Done when.** `let query = Project::query(); run(2, || query.get())` returns the projects of tenant 2.

### GAP-25: each relationship names the filter

- **Today.** `#[has_many(filter = laravel_tenantry::scope(Project::tenant_id))]` on each relationship to a tenant table. The guard stops a relationship without it.
- **Needs.** Model-wide scopes. Relationship queries and eager loads pass through `__query`.
- **Plan.** Remove the `filter` from the README. The related model's scope does the work.
- **Done when.** `User::query().with(User::projects)` inside `run(2, ..)` loads only the projects of tenant 2, with a plain `#[has_many]`.

### GAP-26: the guard stops `find`, route model binding, and models in jobs

- **Today.** `Project::find`, `fresh`, `refresh`, route model binding of a tenant model, and a tenant model stored in a job all read by `id` alone. The guard stops them. The application takes the ID and reads through `scope`.
- **Needs.** Model-wide scopes for the first four. They pass through `query`, so they get the `tenant_id` condition, and the guard lets them pass.
- **Also needs, for a model in a job.** A worker reads a job's models before any code of the job runs, and it has no tenant then. That needs a hook around a job in the framework. It is the same limit as GAP-13.
- **Plan.** Remove the paragraph about these features from the README. Keep the guard as it is: it still checks `db::table` and raw queries.
- **Done when.** A handler that takes `project: Project` returns a 404 for a project of another tenant.

### GAP-27: a database assertion needs `central`

- **Today.** `app.assert_database_count("projects", 1)` reads the table with no tenant, so the guard stops it. The test wraps it in `central(..)`.
- **Why scopes don't close it.** The assertions use table queries, not model queries. A model scope doesn't reach them.
- **Options.** (a) Keep the wrapper. It is one call, and it says that the count spans tenants. (b) Tenantry adds test helpers that take a tenant. (c) The framework lets a test mark its own assertions, and the guard skips them.
- **Plan.** Decide after model-wide scopes exist. Option (a) costs nothing.

### GAP-28: the column names are fixed

- **Today.** The guard looks for a column named `tenant_id`, and passes an update or delete by a column named `id`. The names are the constants `TENANT_COLUMN` and `KEY` in `src/guard.rs`.
- **Needs.** Nothing from the framework. Tenantry can do this now.
- **Plan.** `tenant_table("projects")` keeps both defaults. A second form names the columns for one table, such as `tenant_table_with("projects", "team_id", "uuid")`. The guard holds the two names for each table, and the error messages name the real column. `scope` already takes any column.
- **Done when.** A table with a `team_id` column passes the guard tests that `projects` passes today.

## Order of work

1. GAP-28, at any time.
2. GAP-25 and GAP-26 (without jobs), as soon as model-wide scopes exist. They need no answer to the two open questions beyond `central`.
3. GAP-23 and GAP-24, when the scope can set a default and can read its value when the query runs.
4. GAP-26 for jobs, with GAP-13.
5. GAP-27, last.
