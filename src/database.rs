//! A database of its own for each tenant.

use std::sync::Arc;
use std::time::Duration;

use laravel::config::app::Environment;
use laravel::config::database::{ConnectionConfig, Host, Source};
use laravel::db::{self, AnyConnection, Driver, Migrations};
use laravel_database::db::migrations::Migrator;
use laravel_database::db::migrations::database::drop_all;
use tokio::sync::Mutex;

use crate::registry::{self, Tenant};
use crate::tenant::{self, Scope};
use crate::{Error, Tenancy, TenantId};

pub(crate) type Resolver = Arc<dyn Fn(&Tenant) -> ConnectionConfig + Send + Sync>;

/// How to reach a tenant's database, and the migrations that build it.
#[derive(Clone)]
pub(crate) struct Database {
    pub(crate) migrations: Migrations,
    /// Returns a tenant's connection. Without it, a tenant uses the application's own connection,
    /// with another database.
    pub(crate) connection: Option<Resolver>,
    /// A tenant's database is this prefix, then the tenant's ID.
    pub(crate) prefix: String,
    /// `TENANT_DATABASE_MAX_CONNECTIONS`: the most connections that one tenant's database gets
    /// from one process. Without it, a tenant gets as many as the application's own database.
    pub(crate) max_connections: Option<u32>,
}

/// An unused connection to a tenant's database closes after this time, so that an application
/// with many tenants holds connections only for the tenants in use.
const IDLE: Duration = Duration::from_secs(60);

/// The framework's migrator takes no lock, and two runs on one database fail. A create that fails
/// also forgets a connection that another create of the same tenant could use.
static PREPARING: Mutex<()> = Mutex::const_new(());

tokio::task_local! {
    /// Set for the work that holds [`PREPARING`].
    static HOLDS_THE_LOCK: ();
    /// Set while a tenant's migrations run.
    static MIGRATING: ();
}

/// Runs `work` while no other work of this process builds or migrates a tenant.
#[expect(
    clippy::disallowed_methods,
    reason = "this is the lock; `HOLDS_THE_LOCK` lets work inside it take it again"
)]
pub(crate) async fn one_at_a_time<T>(work: impl Future<Output = T>) -> T {
    // Work that this work awaits would wait for itself.
    if HOLDS_THE_LOCK.try_with(|()| ()).is_ok() {
        return work.await;
    }
    let _held = PREPARING.lock().await;

    HOLDS_THE_LOCK.scope((), work).await
}

/// Runs `work` while no other process migrates the database of `connection`. The lock is the
/// database's own, so it ends when its process ends.
async fn in_one_process<T>(
    connection: &AnyConnection,
    work: impl Future<Output = laravel::Result<T>>,
) -> laravel::Result<T> {
    let mut session = connection.configuration().clone();
    session.max_connections = 1;
    let session = db::manager().connect(session)?;
    let done = async {
        let mut held = session.begin().await?;
        if session.driver() == Driver::Postgres {
            // This lock ends with the transaction.
            let lock = "SELECT pg_advisory_xact_lock(8387231245791425145)";
            held.query(lock).statement().await?;
        } else {
            // This lock ends with the session. MariaDB has no endless wait.
            let lock =
                "SELECT CAST(GET_LOCK(CONCAT('tenantry:', SHA1(DATABASE())), 86400) AS CHAR)";
            let locked = held.query(lock).scalar::<String>().await?;
            if locked.as_deref() != Some("1") {
                return Err(Error::MigrationLock.into());
            }
        }

        work.await
    }
    .await;
    session.close().await;

    done
}

/// The name of the connection to the database of tenant `id`. Returns `None` when tenants have no
/// database of their own.
pub(crate) fn connection(id: &TenantId) -> Option<String> {
    central_connection().map(|_| format!("tenant_{id}"))
}

/// The name of the application's own connection, when tenants have a database of their own.
pub(crate) fn central_connection() -> Option<String> {
    let config = laravel::config();
    config.get::<Tenancy>()?.database.as_ref()?;

    Some(config.database.default.clone())
}

pub(crate) fn is_registered(connection: &str) -> bool {
    db::manager().connection(connection).is_ok()
}

/// Registers the connection to the database of tenant `id`, and returns its name. `tenant` is the
/// tenant's row, when the caller has it.
pub(crate) async fn register(id: &TenantId, tenant: Option<&Tenant>) -> laravel::Result<String> {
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

    let mut connection = match (&database.connection, tenant) {
        (Some(resolve), Some(tenant)) => resolve(tenant),
        (Some(resolve), None) => resolve(&registry::known(id.clone()).await?),
        (None, _) => {
            let central = manager.configuration(&config.database.default)?;
            let database_name = format!("{}{id}", database.prefix);
            let mut connection =
                retarget(&central, |url| with_database(url, &database_name))?.idle_timeout(IDLE);
            if let Some(max_connections) = database.max_connections {
                connection.max_connections = max_connections;
            }
            connection
        }
    };
    let copy = copy().await?;
    // Tenantry can't rename the database of a connection that isn't a URL.
    if !copy.is_empty()
        && let Ok(copied) = retarget(&connection, |url| with_suffix(url, &copy))
    {
        connection = copied;
    }
    manager.add_connection(name.clone(), connection);
    if let Err(error) = DatabaseName::of(&manager.connection(&name)?) {
        manager.remove_connection(&name);
        return Err(error.into());
    }

    Ok(name)
}

/// The name of a tenant's database on its server, short enough that the server keeps it whole.
/// PostgreSQL cuts a name after 63 bytes, so a longer name could reach the database of the tenant
/// whose name is the cut one. MySQL and MariaDB refuse a name over 64 characters.
struct DatabaseName(String);

impl DatabaseName {
    /// The database that `connection` names. Returns `None` for SQLite, whose file has no such
    /// limit, and for a connection that isn't a URL, which names no database that Tenantry reads.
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

    /// The name, quoted for a statement on a server of `driver`.
    fn quoted(&self, driver: Driver) -> String {
        match driver {
            Driver::Postgres | Driver::Sqlite => format!("\"{}\"", self.0.replace('"', "\"\"")),
            Driver::MySql | Driver::MariaDb => format!("`{}`", self.0.replace('`', "``")),
        }
    }
}

/// The framework gives each running test a numbered copy of the application's database, such as
/// `portal_2`. Returns the part of the name that numbers the copy, such as `_2`. A tenant's
/// database gets the same part, so two running tests don't share it.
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
        Driver::Sqlite => (FILE, file_stem(url)),
    };
    let current = central.query(current).scalar::<String>().await?;
    let current = current.as_deref().and_then(file_stem);

    Ok(current
        .zip(configured)
        .and_then(|(current, configured)| current.strip_prefix(configured))
        .unwrap_or_default()
        .to_owned())
}

/// Reads the file of a SQLite database. An in-memory database has an empty one.
const FILE: &str = "SELECT file FROM pragma_database_list WHERE name = 'main'";

/// `connection`, with each of its URLs changed by `swap`.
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

/// `url` with `database` in place of its database. A SQLite URL gets the file `{database}.sqlite`
/// beside its own file, and an in-memory database stays in memory.
fn with_database(url: &str, database: &str) -> Option<String> {
    let (location, options) = url.split_at(url.find('?').unwrap_or(url.len()));

    if location.starts_with("sqlite:") {
        if location.ends_with(":memory:") || options.contains("mode=memory") {
            return Some(url.to_owned());
        }
        let directory = &location[..=location.rfind(['/', ':'])?];
        // SQLite creates the file only in this mode.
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

/// `url` with `suffix` after the name of its database. A SQLite file gets `suffix` before its
/// extension, and an in-memory database stays as it is.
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

/// The name of a database, or of a SQLite file without its directory and its extension. `location`
/// is a name, a file, or a SQLite URL. An in-memory database has no file.
fn file_stem(location: &str) -> Option<&str> {
    let location = &location[..location.find('?').unwrap_or(location.len())];
    let file = location.rsplit(['/', ':']).next()?;
    let stem = file.rfind('.').map_or(file, |dot| &file[..dot]);

    (!stem.is_empty() && !location.ends_with(":memory:")).then_some(stem)
}

/// The database that a PostgreSQL or MySQL URL names.
fn database_of(url: &str) -> Option<&str> {
    let location = &url[..url.find('?').unwrap_or(url.len())];
    let database = &location[path_of(location)? + 1..];

    (!database.is_empty()).then_some(database)
}

/// Where the path of a URL starts: the first `/` after its host.
fn path_of(location: &str) -> Option<usize> {
    let host = location.find("://")? + 3;

    Some(host + location[host..].find('/')?)
}

/// Runs the pending tenant migrations on the database of the tenant with the ID `tenant`, and
/// returns how many migrations ran. Call it after you add a tenant migration.
/// [`tenants::create`](crate::tenants::create) calls it for a new tenant. The migrations run as
/// the tenant, so their code can read [`id`](crate::id).
///
/// On PostgreSQL, MySQL, and MariaDB, it creates the database first when the server doesn't have
/// it. SQLite creates its own file.
///
/// # Errors
///
/// Returns an error when the application has no
/// [tenant database](crate::TenantryServiceProvider::tenant_database), when the tenant doesn't
/// exist, or when a migration fails. A tenant migration that
/// calls it gets an error, because one tenant's migrations run at a time.
pub async fn migrate(tenant: impl Into<TenantId>) -> laravel::Result<usize> {
    let id = tenant.into();
    if central_connection().is_none() {
        return Err(Error::NoTenantDatabase.into());
    }
    // Only a tenant in the `tenants` table gets a database. The work that builds a tenant runs as
    // the tenant before the table has it.
    let tenant = match Scope::current() {
        Some(Scope::Tenant(current, Some(tenant))) if current == id => tenant,
        _ => Arc::new(registry::known(id.clone()).await?),
    };

    prepare(&id, Some(&tenant)).await
}

/// Creates the database of tenant `id` when its server doesn't have it, and runs the pending
/// tenant migrations on it.
pub(crate) async fn prepare(id: &TenantId, tenant: Option<&Tenant>) -> laravel::Result<usize> {
    // A migration that runs the migrations would run itself.
    if MIGRATING.try_with(|()| ()).is_ok() {
        return Err(Error::MigratesInMigration.into());
    }
    let name = register(id, tenant).await?;
    let config = laravel::config();
    let migrations = config
        .get::<Tenancy>()
        .and_then(|tenancy| tenancy.database.as_ref())
        .map(|database| &database.migrations)
        .ok_or(Error::NoTenantDatabase)?;
    let manager = db::manager();
    let registered = manager.connection(&name)?;

    // SQLite creates its own file, and an in-memory database belongs to its connection.
    // In a test, the registered connection never commits, and each test would build the tables
    // again. So any other database gets a connection that commits, and is built once.
    let committing = match registered.driver() {
        Driver::Sqlite => None,
        _ => Some(manager.connect(registered.configuration().clone())?),
    };
    let migrator = Migrator {
        connection: committing.clone().unwrap_or(registered),
        migrations,
    };
    let ran = async {
        if let Some(connection) = &committing {
            one_at_a_time(create(connection)).await?;
        }
        // A migration runs as its tenant, so its code can read the tenant's ID. The migrations
        // take the lock after the work enters the tenant, so a `TenantEntered` listener can
        // prepare a database too. Each scope copies the work that it wraps, so the box keeps the
        // stack small when a listener builds a tenant.
        let tenant = tenant.cloned().map(Arc::new);
        tenant::run_as(id.clone(), tenant, || {
            Box::pin(one_at_a_time(async {
                let migrating = MIGRATING.scope((), migrator.migrate(|_| {}));
                match &committing {
                    Some(connection) => in_one_process(connection, migrating).await,
                    None => migrating.await,
                }
            }))
        })
        .await
    }
    .await;
    if let Some(connection) = committing {
        connection.close().await;
    }

    ran
}

/// Creates the database that `connection` names, when its server doesn't have it. A connection
/// that isn't a URL names no database that Tenantry can read, so its database must exist.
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

        // PostgreSQL has no `IF NOT EXISTS` here. Another process can create the database between
        // the check and the statement, so check again when the statement fails.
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

/// Drops the database of tenant `id`, and forgets its connection. On SQLite, other processes can
/// hold a connection to the file, and a new file would leave them on the old one. So the file
/// stays, and its tables are dropped.
pub(crate) async fn destroy(id: &TenantId, tenant: &Tenant) -> laravel::Result<()> {
    if central_connection().is_none() {
        return Ok(());
    }
    let name = register(id, Some(tenant)).await?;
    let manager = db::manager();
    let connection = manager.connection(&name)?;
    manager.remove_connection(&name);

    // A test's own connection to the database stays open, and the next test uses its tables.
    if laravel::config().app.env == Environment::Testing {
        return Ok(());
    }

    if connection.driver() == Driver::Sqlite {
        // Another process can drop the same tables at the same moment, and then a drop fails.
        // The next try reads the tables that are left.
        let mut dropped = drop_all(&connection).await;
        for _ in 0..9 {
            if dropped.is_ok() {
                break;
            }
            dropped = drop_all(&connection).await;
        }
        connection.close().await;
        return dropped;
    }
    connection.close().await;
    let (server, database) = server(&connection)?.ok_or(Error::NotAUrl)?;
    let force = match connection.driver() {
        // Other servers of the application can hold idle connections to the database.
        Driver::Postgres => " WITH (FORCE)",
        _ => "",
    };
    let sql = format!(
        "DROP DATABASE IF EXISTS {}{force}",
        database.quoted(connection.driver())
    );
    let dropped = statement(&server, sql).await;
    server.close().await;

    dropped
}

/// A connection to the server of `connection`, on a database that every server has, and the name
/// of the database that `connection` uses. Returns `None` for SQLite, and when `connection` isn't
/// a URL.
fn server(connection: &AnyConnection) -> laravel::Result<Option<(AnyConnection, DatabaseName)>> {
    let Some(database) = DatabaseName::of(connection)? else {
        return Ok(None);
    };
    let always_there = match connection.driver() {
        Driver::Postgres => "postgres",
        // Every MySQL and MariaDB account can open this database.
        Driver::MySql | Driver::MariaDb => "information_schema",
        Driver::Sqlite => return Ok(None),
    };

    let mut server = retarget(connection.configuration(), |url| {
        with_database(url, always_there)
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
