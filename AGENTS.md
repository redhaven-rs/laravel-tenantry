# laravel-tenantry

Run `scripts/check` before you finish a change. It runs what CI runs on SQLite. CI also runs the tests on PostgreSQL, MySQL, and MariaDB. To run them on one of those, set `TENANTRY_TEST_DATABASE` to its URL, as `.github/workflows/tests.yml` does.

## Rules are checks

Each rule of this crate is a check, and each failure names its fix:

- `clippy.toml`: the functions and types that the crate replaces, such as a spawn that loses the tenant.
- The top of `src/lib.rs`: the lints for the library alone.
- `crates/`: code that needs nothing of tenants or of the framework, so the compiler keeps them out. `crates/guard` is the SQL check, `crates/host` the hosts of requests, and `crates/database-url` the URLs of tenant databases, and `crates/macros` the attributes of tenant models. One module of `src/` is the way in to each.
- `tests/architecture.rs`: which module uses which, and which modules use each framework surface and each crate of `crates/`. The library crates have no `//` comments, and no doc lines on items that aren't `pub`.
- `tests/lifecycle.rs`: a Stateright model of one tenant's create, work, migrate, down, up, and delete in two processes, with a crash at any step. Its `AWAITS` lists the `.await`s of each function that it models, and `tests/architecture.rs` fails when src/ differs. Then change the model's steps first, and `AWAITS` after them.
- `scripts/semver`: CI compares the public API of each crate with its version on crates.io. A break needs a new minor version in `Cargo.toml`. A tag such as `v0.2.0` on main publishes the five crates, from `.github/workflows/release.yml`.
- `scripts/mutants-in-diff`: CI runs it on each pull request, on each database. A missed mutant is a changed line that no test checks. Run `scripts/mutants-in-diff --last` to see them on SQLite before you push.

When a review corrects the same mistake twice, add a check instead of a line in this file. Take the first that fits: a type that makes the mistake impossible, a `clippy.toml` entry, a lint, a rule in `tests/architecture.rs`, a behaviour test. Write its message for the next agent, and name the fix in it.

## Docs

Write doc comments like the ones around them: short sentences, one fact each, in the crate's own words: tenant, central, tenant table, resolver.
