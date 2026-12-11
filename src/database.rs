//! A database of its own for each tenant.

use std::sync::Arc;
use std::time::Duration;

use laravel::config::app::Environment;
use laravel::config::database::{ConnectionConfig, Host, Source};
use laravel::db::{self, AnyConnection, Driver, Migrations};
use laravel_database::db::migrations::Migrator;
use laravel_database::db::migrations::database::drop_all;
use tokio::sync::Mutex;

use crate::tenant::{self, Tenant};
use crate::{Error, Tenancy};

pub(crate) type Resolver = Arc<dyn Fn(&Tenant) -> ConnectionConfig + Send + Sync>;

#[derive(Clone)]
pub(crate) struct Database {
    pub(crate) migrations: Migrations,
    pub(crate) connection: Option<Resolver>,
    pub(crate) prefix: String,
    pub(crate) max_connections: Option<u32>,
}

const AN_UNUSED_CONNECTION_CLOSES_AFTER: Duration = Duration::from_secs(60);

static ONE_MIGRATOR_AT_A_TIME: Mutex<()> = Mutex::const_new(());

tokio::task_local! {
    /// Set for the work that holds [`ONE_MIGRATOR_AT_A_TIME`].
    static HOLDS_THE_LOCK: ();
    /// Set for the work that holds the lock on a tenant's database, from [`in_one_process`].
    static HOLDS_A_DATABASE: ();
}

pub(crate) struct Unlocked(());

impl Unlocked {
    pub(crate) fn here() -> Result<Self, Error> {
        match HOLDS_A_DATABASE.try_with(|()| ()) {
            Ok(()) => Err(Error::MigratesInMigration),
            Err(_) => Ok(Self(())),
        }
    }
}

#[expect(
    clippy::disallowed_methods,
    reason = "this is the lock; `HOLDS_THE_LOCK` lets work inside it take it again"
)]
pub(crate) async fn one_at_a_time<T>(work: impl Future<Output = T>) -> T {
    if HOLDS_THE_LOCK.try_with(|()| ()).is_ok() {
        return work.await;
    }
    let _held = ONE_MIGRATOR_AT_A_TIME.lock().await;

    HOLDS_THE_LOCK.scope((), work).await
}

async fn in_one_process<T>(
    _: Unlocked,
    connection: &AnyConnection,
    work: impl Future<Output = laravel::Result<T>>,
) -> laravel::Result<T> {
    let work = HOLDS_A_DATABASE.scope((), work);

    if connection.driver() == Driver::Sqlite {
        let _held = lock_file(connection).await?;
        return work.await;
    }
    let (session, database) = if let Some((server, database)) = server(connection)? {
        (server, Some(database.0))
    } else {
        let mut session = connection.configuration().clone();
        session.max_connections = 1;
        (db::manager().connect(session)?, None)
    };
    let done = async {
        let mut held = session.begin().await?;
        if session.driver() == Driver::Postgres {
            let until_the_transaction_ends = "SELECT pg_advisory_xact_lock(hashtextextended(\
                COALESCE($1::text, current_database()::text), 8387231245791425145))";
            let lock = held.query(until_the_transaction_ends).bind(database);
            lock.statement().await?;
        } else {
            let until_the_session_ends_or_a_day_as_mariadb_has_no_endless_wait =
                "SELECT CAST(GET_LOCK(CONCAT('tenantry:', SHA1(COALESCE(?, DATABASE()))), 86400) \
                 AS CHAR)";
            let lock = held
                .query(until_the_session_ends_or_a_day_as_mariadb_has_no_endless_wait)
                .bind(database);
            if lock.scalar::<String>().await?.as_deref() != Some("1") {
                return Err(Error::MigrationLock.into());
            }
        }

        work.await
    }
    .await;
    session.close().await;

    done
}

async fn lock_file(connection: &AnyConnection) -> laravel::Result<Option<std::fs::File>> {
    let database = connection
        .query(SQLITE_FILE_OR_EMPTY_IN_MEMORY)
        .scalar::<String>()
        .await?;
    let Some(database) = database.filter(|file| !file.is_empty()) else {
        return Ok(None);
    };
    let file = std::fs::File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(format!("{database}-tenantry"))?;
    #[expect(
        clippy::disallowed_methods,
        reason = "the thread only waits for the lock, and reads nothing of the tenant"
    )]
    let locked = tokio::task::spawn_blocking(move || file.lock().map(|()| file));

    Ok(Some(locked.await.map_err(std::io::Error::other)??))
}

pub(crate) fn is_registered(connection: &str) -> bool {
    db::manager().connection(connection).is_ok()
}

pub(crate) async fn register(tenant: &Tenant) -> laravel::Result<String> {
    let id = &tenant.id;
    let config = laravel::config();
    let database = config
        .get::<Tenancy>()
        .and_then(|tenancy| tenancy.database.as_ref())
        .ok_or(Error::NoTenantDatabase)?;
    let name = format!("tenant_{id}");
    let manager = db::manager();
    if manager.connection(&name).is_ok() {
        return Ok(name);
    }

    let mut connection = if let Some(resolve) = &database.connection {
        resolve(tenant)
    } else {
        let central = manager.configuration(&config.database.default)?;
        let database_name = format!("{}{id}", database.prefix);
        let mut connection = retarget(&central, |url| with_database(url, &database_name))?
            .idle_timeout(AN_UNUSED_CONNECTION_CLOSES_AFTER);
        if let Some(max_connections) = database.max_connections {
            connection.max_connections = max_connections;
        }
        connection
    };
    let copy = copy().await?;
    if !copy.is_empty()
        && let Ok(only_a_url_renames) = retarget(&connection, |url| with_suffix(url, &copy))
    {
        connection = only_a_url_renames;
    }
    manager.add_connection(name.clone(), connection);
    if let Err(error) = DatabaseName::of(&manager.connection(&name)?) {
        manager.remove_connection(&name);
        return Err(error.into());
    }

    Ok(name)
}

struct DatabaseName(String);

impl DatabaseName {
    fn of(connection: &AnyConnection) -> Result<Option<Self>, Error> {
        let driver = connection.driver();
        if driver == Driver::Sqlite {
            return Ok(None);
        }
        let Source::Url(url) = &connection.configuration().source else {
            return Ok(None);
        };
        let name = database_of(url).ok_or(Error::NotAUrl)?;
        let (length, limit) = match driver {
            Driver::Postgres => (name.len(), 63),
            _ => (name.chars().count(), 64),
        };
        if length > limit {
            return Err(Error::LongDatabaseName {
                database: name.to_owned(),
                limit,
            });
        }

        Ok(Some(Self(name.to_owned())))
    }

    fn quoted(&self, driver: Driver) -> String {
        match driver {
            Driver::Postgres | Driver::Sqlite => format!("\"{}\"", self.0.replace('"', "\"\"")),
            Driver::MySql | Driver::MariaDb => format!("`{}`", self.0.replace('`', "``")),
        }
    }
}

async fn copy() -> laravel::Result<String> {
    let config = laravel::config();
    if config.app.env != Environment::Testing {
        return Ok(String::new());
    }
    let central = db::manager().connection(&config.database.default)?;
    let Source::Url(url) = &central.configuration().source else {
        return Ok(String::new());
    };
    let (current, configured) = match central.driver() {
        Driver::Postgres => ("SELECT current_database()::text", database_of(url)),
        Driver::MySql | Driver::MariaDb => ("SELECT CAST(DATABASE() AS CHAR)", database_of(url)),
        Driver::Sqlite => (SQLITE_FILE_OR_EMPTY_IN_MEMORY, file_stem(url)),
    };
    let current = central.query(current).scalar::<String>().await?;
    let current = current.as_deref().and_then(file_stem);

    Ok(current
        .zip(configured)
        .and_then(|(current, configured)| current.strip_prefix(configured))
        .unwrap_or_default()
        .to_owned())
}

const SQLITE_FILE_OR_EMPTY_IN_MEMORY: &str =
    "SELECT file FROM pragma_database_list WHERE name = 'main'";

fn retarget(
    connection: &ConnectionConfig,
    swap: impl Fn(&str) -> Option<String>,
) -> Result<ConnectionConfig, Error> {
    let swap = |url: &str| swap(url).ok_or(Error::NotAUrl);
    let Source::Url(url) = &connection.source else {
        return Err(Error::NotAUrl);
    };

    let mut connection = connection.clone();
    connection.source = Source::Url(swap(url)?);
    let endpoints = [&mut connection.write, &mut connection.read];
    for host in endpoints
        .into_iter()
        .flatten()
        .flat_map(|endpoint| &mut endpoint.hosts)
    {
        if let Host::Url(url) = host {
            *url = swap(url)?;
        }
    }

    Ok(connection)
}

fn with_database(url: &str, database: &str) -> Option<String> {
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

fn with_suffix(url: &str, suffix: &str) -> Option<String> {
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

fn file_stem(location: &str) -> Option<&str> {
    let location = &location[..location.find('?').unwrap_or(location.len())];
    let file = location.rsplit(['/', ':']).next()?;
    let stem = file.rfind('.').map_or(file, |dot| &file[..dot]);

    (!stem.is_empty() && !location.ends_with(":memory:")).then_some(stem)
}

fn database_of(url: &str) -> Option<&str> {
    let location = &url[..url.find('?').unwrap_or(url.len())];
    let database = &location[path_of(location)? + 1..];

    (!database.is_empty()).then_some(database)
}

fn path_of(location: &str) -> Option<usize> {
    let host = location.find("://")? + 3;

    Some(host + location[host..].find('/')?)
}

pub(crate) async fn prepare(
    tenant: &Tenant,
    check: impl Future<Output = laravel::Result<()>>,
) -> laravel::Result<usize> {
    let unlocked = Unlocked::here()?;
    let name = register(tenant).await?;
    let config = laravel::config();
    let migrations = config
        .get::<Tenancy>()
        .and_then(|tenancy| tenancy.database.as_ref())
        .map(|database| &database.migrations)
        .ok_or(Error::NoTenantDatabase)?;
    let manager = db::manager();
    let registered = manager.connection(&name)?;

    let the_connection_owns_an_sqlite_database = registered.driver() == Driver::Sqlite;
    let commits_in_a_test_too = if the_connection_owns_an_sqlite_database {
        None
    } else {
        Some(manager.connect(registered.configuration().clone())?)
    };
    let migrator = Migrator {
        connection: commits_in_a_test_too.clone().unwrap_or(registered),
        migrations,
    };
    let built = async {
        check.await?;
        if let Some(connection) = &commits_in_a_test_too {
            create(connection).await?;
        }
        migrator.migrate(|_| {}).await
    };
    let row = Arc::new(tenant.clone());
    let entered = tenant::within(tenant.id.clone(), Some(row), || {
        Box::pin(in_one_process(unlocked, &migrator.connection, built))
    });
    let ran = Box::pin(one_at_a_time(entered)).await;
    if let Some(connection) = commits_in_a_test_too {
        connection.close().await;
    }

    ran
}

async fn create(connection: &AnyConnection) -> laravel::Result<()> {
    let Some((server, database)) = server(connection)? else {
        return Ok(());
    };
    let created = async {
        let quoted = database.quoted(connection.driver());
        if connection.driver() != Driver::Postgres {
            let sql = format!("CREATE DATABASE IF NOT EXISTS {quoted}");
            return statement(&server, sql).await;
        }

        let name = database.0.as_str();
        let exists = async || {
            let found = db::query!(
                &server,
                "SELECT datname::text FROM pg_database WHERE datname = {name}"
            );
            Ok::<_, laravel::Error>(!found.select_as::<String>().await?.is_empty())
        };
        if exists().await? {
            return Ok(());
        }
        let sql = format!("CREATE DATABASE {quoted}");
        match statement(&server, sql).await {
            Err(error) if !exists().await? => Err(error),
            _ => Ok(()),
        }
    }
    .await;
    server.close().await;

    created
}

pub(crate) async fn destroy<T>(
    unlocked: Unlocked,
    tenant: &Tenant,
    then: impl Future<Output = laravel::Result<T>>,
) -> laravel::Result<T> {
    if tenant::central_connection().is_none() {
        return then.await;
    }
    let name = register(tenant).await?;
    let manager = db::manager();
    let connection = manager.connection(&name)?;
    manager.remove_connection(&name);

    let dropped = async {
        drop_database(&connection).await?;
        then.await
    };
    in_one_process(unlocked, &connection, dropped).await
}

async fn drop_database(connection: &AnyConnection) -> laravel::Result<()> {
    let the_next_test_uses_its_tables = laravel::config().app.env == Environment::Testing;
    if the_next_test_uses_its_tables {
        return Ok(());
    }

    if connection.driver() == Driver::Sqlite {
        let dropped = drop_all(connection).await;
        connection.close().await;
        return dropped;
    }
    connection.close().await;
    let (server, database) = server(connection)?.ok_or(Error::NotAUrl)?;
    let closing_idle_connections_of_other_servers = match connection.driver() {
        Driver::Postgres => " WITH (FORCE)",
        _ => "",
    };
    let sql = format!(
        "DROP DATABASE IF EXISTS {}{closing_idle_connections_of_other_servers}",
        database.quoted(connection.driver())
    );
    let dropped = statement(&server, sql).await;
    server.close().await;

    dropped
}

fn server(connection: &AnyConnection) -> laravel::Result<Option<(AnyConnection, DatabaseName)>> {
    let Some(database) = DatabaseName::of(connection)? else {
        return Ok(None);
    };
    let every_account_can_open = match connection.driver() {
        Driver::Postgres => "postgres",
        Driver::MySql | Driver::MariaDb => "information_schema",
        Driver::Sqlite => return Ok(None),
    };

    let mut server = retarget(connection.configuration(), |url| {
        with_database(url, every_account_can_open)
    })?;
    server.read = None;
    server.init_sql.clear();
    server.max_connections = 1;

    Ok(Some((db::manager().connect(server)?, database)))
}

#[expect(
    clippy::disallowed_types,
    reason = "the one place that sends SQL text; its callers quote each name in it"
)]
async fn statement(connection: &AnyConnection, sql: String) -> laravel::Result<()> {
    use laravel::db::sqlx::AssertSqlSafe;

    connection
        .query(AssertSqlSafe(sql))
        .statement()
        .await
        .map(drop)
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
