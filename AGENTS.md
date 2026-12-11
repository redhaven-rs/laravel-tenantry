# laravel-tenantry

Run `scripts/check` before you finish a change. It runs what CI runs on SQLite. CI also runs the tests on PostgreSQL, MySQL, and MariaDB. To run them on one of those, set `TENANTRY_TEST_DATABASE` to its URL, as `.github/workflows/tests.yml` does.

## Rules are checks

Each rule of this crate is a check, and each failure names its fix:

- `clippy.toml`: the functions and types that the crate replaces, such as a spawn that loses the tenant.
- The top of `src/lib.rs`: the lints for the library alone.
- `crates/guard`: the SQL check, in a crate of its own. Its one dependency is `sqlparser`, so the compiler keeps tenants and the framework out of it. `src/guard.rs` is the one way in.
- `tests/architecture.rs`: which module uses which, and which modules use each framework surface. The library crates have no `//` comments, and the count of doc lines on items that aren't `pub` only goes down.
- `tests/lifecycle.rs`: a Stateright model of one tenant's create, work, migrate, and delete in two processes. A change to the `.await`s or the locks of those functions changes the model too.
- `cargo semver-checks --only-explicit-features --features database-sqlite`: CI compares the public API with the version on crates.io. A break needs a new minor version in `Cargo.toml`.
- `scripts/mutants-in-diff`: CI runs it on each pull request, on each database. A missed mutant is a changed line that no test checks. Run `scripts/mutants-in-diff --last` to see them on SQLite before you push.

When a review corrects the same mistake twice, add a check instead of a line in this file. Take the first that fits: a type that makes the mistake impossible, a `clippy.toml` entry, a lint, a rule in `tests/architecture.rs`, a behaviour test. Write its message for the next agent, and name the fix in it.

## Docs

Write doc comments like the ones around them: short sentences, one fact each, in the crate's own words: tenant, central, tenant table, resolver.
