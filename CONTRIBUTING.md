# Contributing

Each rule of this crate is a check, and each failure names its fix. [`AGENTS.md`](AGENTS.md) lists the checks. It is for people as much as for agents, so read it first.

## Set up

- Rust 1.99 or later. `rust-version` in `Cargo.toml` names it.
- `cargo install cargo-nextest cargo-mutants cargo-semver-checks`. `scripts/mutants-in-diff` needs the first two, and `scripts/semver` needs the third.
- Docker, to run the tests on a database server.

## Before you push

1. Run `scripts/check`. It runs what CI runs on SQLite.
2. If your change reaches a database, run the tests on each server too. Start them as CI does:

   ```sh
   docker run -d --rm --name tenantry-pg -e POSTGRES_PASSWORD=secret -e POSTGRES_DB=tenantry -p 5432:5432 postgres:17
   docker run -d --rm --name tenantry-mysql -e MYSQL_ROOT_PASSWORD=secret -e MYSQL_DATABASE=tenantry -p 3306:3306 mysql:8.4
   docker run -d --rm --name tenantry-mariadb -e MARIADB_ROOT_PASSWORD=secret -e MARIADB_DATABASE=tenantry -p 3307:3306 mariadb:11.7
   ```

   MariaDB 11.6.2 and later need `SET GLOBAL innodb_snapshot_isolation = OFF` once it starts. The section "Tenantry's own tests" of the [README](README.md#tenantrys-own-tests) gives the URL for each server.
3. Run `scripts/mutants-in-diff --last`. A missed mutant is a changed line that no test checks. Add a test that fails for it. If a line runs only on a server, run the script on that server first, with `TENANTRY_TEST_DATABASE` set.

## When a check fails

Read its message. It says what is wrong and how to fix it. Fix the code, not the check.

If you think a check is wrong, change it in a pull request of its own, and say why. A check is a rule of the crate, so its owner reviews the change.

## Pull requests

Branch from `main`, and open the pull request against `main`. A pull request merges when:

- One person other than its author approves it.
- The owner in [`.github/CODEOWNERS`](.github/CODEOWNERS) approves it, if it changes a file that holds rules. The `rules` job of CI warns on each such file.
- Each CI job passes: `tests`, `semver`, `rules`, and `mutants (0)` to `mutants (3)`. CI runs the tests on SQLite, PostgreSQL, MySQL, and MariaDB.
- Each review conversation is resolved.

A push after an approval cancels the approval.

A break of the public API needs a new minor version in `Cargo.toml`. The `semver` job fails until it has one.

## Agents

Claude Code reads [`CLAUDE.md`](CLAUDE.md), which loads `AGENTS.md`. A hook in `.claude/settings.json` runs `scripts/check` before the agent stops. Other agents read `AGENTS.md`.

An agent works with your account. So its pull requests are yours, and you answer for them in review.

## Releases

An admin of the repository releases. The tag, such as `v0.2.0`, names a commit of `main` and the version in `Cargo.toml`. Then `.github/workflows/release.yml` publishes the five crates to crates.io. Only an admin can push a `v*` tag.
