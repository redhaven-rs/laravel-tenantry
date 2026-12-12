//! The database URLs of `laravel-tenantry`. A tenant's database has the URL of the application's
//! own database, with another database in it.
//!
//! The crate knows the text of URLs, and nothing of tenants or of the framework. So the compiler
//! keeps the rest of `laravel-tenantry` out of it.

#![warn(
    missing_docs,
    unreachable_pub,
    clippy::allow_attributes,
    clippy::dbg_macro,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::let_underscore_must_use,
    clippy::panic,
    clippy::print_stderr,
    clippy::print_stdout,
    clippy::todo,
    clippy::unimplemented,
    clippy::unwrap_used
)]

/// Returns `url` with `database` in place of its database. A SQLite URL gets the file
/// `{database}.sqlite` beside its own, with `mode=rwc` unless it sets a mode. A SQLite URL in
/// memory stays as it is.
#[must_use]
pub fn with_database(url: &str, database: &str) -> Option<String> {
    let (location, options) = url.split_at(url.find('?').unwrap_or(url.len()));

    if location.starts_with("sqlite:") {
        if location.ends_with(":memory:") || options.contains("mode=memory") {
            return Some(url.to_owned());
        }
        let directory = &location[..=location.rfind(['/', ':'])?];
        let options = match options {
            "" => "?mode=rwc".to_owned(),
            options if options.contains("mode=") => options.to_owned(),
            options => format!("{options}&mode=rwc"),
        };
        return Some(format!("{directory}{database}.sqlite{options}"));
    }

    let server = &location[..=path_of(location)?];
    Some(format!("{server}{database}{options}"))
}

/// Returns `url` with `suffix` after the name of its database, or of its SQLite file. A SQLite URL in
/// memory stays as it is.
#[must_use]
pub fn with_suffix(url: &str, suffix: &str) -> Option<String> {
    let (location, options) = url.split_at(url.find('?').unwrap_or(url.len()));
    if !location.starts_with("sqlite:") {
        return with_database(url, &format!("{}{suffix}", database_of(url)?));
    }
    let Some(stem) = file_stem(location) else {
        return Some(url.to_owned());
    };
    let extension = location.len() - location.rsplit(['/', ':']).next()?.len() + stem.len();

    Some(format!(
        "{}{suffix}{}{options}",
        &location[..extension],
        &location[extension..]
    ))
}

/// Returns the name of the file of a SQLite URL or path, without its extension. It returns `None`
/// for a SQLite database in memory.
#[must_use]
pub fn file_stem(location: &str) -> Option<&str> {
    let location = &location[..location.find('?').unwrap_or(location.len())];
    let file = location.rsplit(['/', ':']).next()?;
    let stem = file.rfind('.').map_or(file, |dot| &file[..dot]);

    (!stem.is_empty() && !location.ends_with(":memory:")).then_some(stem)
}

/// Returns the name of the database of a server URL, such as `portal` in
/// `postgres://db:5432/portal`.
#[must_use]
pub fn database_of(url: &str) -> Option<&str> {
    let location = &url[..url.find('?').unwrap_or(url.len())];
    let database = &location[path_of(location)? + 1..];

    (!database.is_empty()).then_some(database)
}

fn path_of(location: &str) -> Option<usize> {
    let host = location.find("://")? + 3;

    Some(host + location[host..].find('/')?)
}

#[cfg(test)]
mod tests {
    use super::{database_of, file_stem, with_database, with_suffix};

    #[test]
    fn a_server_url_gets_the_database() {
        let swapped = |url| with_database(url, "tenant_acme");

        assert_eq!(
            swapped("postgres://app:secret@127.0.0.1:5432/portal").as_deref(),
            Some("postgres://app:secret@127.0.0.1:5432/tenant_acme")
        );
        assert_eq!(
            swapped("mysql://app@db/portal?ssl-mode=required").as_deref(),
            Some("mysql://app@db/tenant_acme?ssl-mode=required")
        );
        assert_eq!(swapped("postgres://db"), None);
        assert_eq!(swapped("portal"), None);
    }

    #[test]
    fn a_sqlite_url_gets_a_file_beside_its_own() {
        let swapped = |url| with_database(url, "tenant_acme").unwrap();

        assert_eq!(swapped("sqlite::memory:"), "sqlite::memory:");
        assert_eq!(
            swapped("sqlite://db.sqlite?mode=memory&cache=shared"),
            "sqlite://db.sqlite?mode=memory&cache=shared"
        );
        assert_eq!(
            swapped("sqlite://database/database.sqlite"),
            "sqlite://database/tenant_acme.sqlite?mode=rwc"
        );
        assert_eq!(
            swapped("sqlite:app.db?mode=ro"),
            "sqlite:tenant_acme.sqlite?mode=ro"
        );
        assert_eq!(
            swapped("sqlite:///var/app.db?busy_timeout=5"),
            "sqlite:///var/tenant_acme.sqlite?busy_timeout=5&mode=rwc"
        );
    }

    #[test]
    fn a_url_gets_a_suffix_after_the_name_of_its_database() {
        let copied = |url| with_suffix(url, "_2").unwrap();

        assert_eq!(
            copied("mysql://app@db/tenant_acme?ssl-mode=required"),
            "mysql://app@db/tenant_acme_2?ssl-mode=required"
        );
        assert_eq!(
            copied("sqlite://database/tenant_acme.sqlite?mode=rwc"),
            "sqlite://database/tenant_acme_2.sqlite?mode=rwc"
        );
        assert_eq!(copied("sqlite:acme"), "sqlite:acme_2");
        assert_eq!(copied("sqlite::memory:"), "sqlite::memory:");
        assert_eq!(with_suffix("postgres://db", "_2"), None);
    }

    #[test]
    fn a_database_or_a_file_has_a_name() {
        assert_eq!(file_stem("portal_2"), Some("portal_2"));
        assert_eq!(file_stem("/var/app/database_2.sqlite"), Some("database_2"));
        assert_eq!(
            file_stem("sqlite://database/database.sqlite?mode=rwc"),
            Some("database")
        );
        assert_eq!(file_stem("sqlite::memory:"), None);
        assert_eq!(file_stem(""), None);
    }

    #[test]
    fn a_server_url_names_its_database() {
        assert_eq!(
            database_of("postgres://app@db:5432/portal?sslmode=require"),
            Some("portal")
        );
        assert_eq!(database_of("postgres://app@db/"), None);
        assert_eq!(database_of("postgres://app@db"), None);
    }
}
