//! A database of its own for each tenant.

use std::sync::Arc;
use std::time::Duration;

use laravel::config::app::Environment;
use laravel::config::database::{ConnectionConfig, Host, Source};
use laravel::db::{self, AnyConnection, Driver, Migrations};
use laravel_database::db::migrations::Migrator;
use laravel_database::db::migrations::database::drop_all;
use laravel_tenantry_database_url::{database_of, file_stem, with_database, with_suffix};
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

async fn with_the_lock_of_0_1<T>(
    connection: &AnyConnection,
    work: impl Future<Output = laravel::Result<T>>,
) -> laravel::Result<T> {
    if connection.driver() != Driver::Postgres {
        return work.await;
    }
    if let Some((server, database)) = server(connection)? {
        let found = found(&server, &database).await;
        server.close().await;
        if !found? {
            return work.await;
        }
    }
    let mut session = connection.configuration().clone();
    session.max_connections = 1;
    let session = db::manager().connect(session)?;
    let done = async {
        let mut held = session.begin().await?;
        let in_the_database_until_the_transaction_ends =
            "SELECT pg_advisory_xact_lock(8387231245791425145)";
        let lock = held.query(in_the_database_until_the_transaction_ends);
        lock.statement().await?;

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
        let migrated = with_the_lock_of_0_1(&migrator.connection, migrator.migrate(|_| {}));
        Box::pin(migrated).await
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

        if found(&server, &database).await? {
            return Ok(());
        }
        let sql = format!("CREATE DATABASE {quoted}");
        match statement(&server, sql).await {
            Err(error) if !found(&server, &database).await? => Err(error),
            _ => Ok(()),
        }
    }
    .await;
    server.close().await;

    created
}

async fn found(server: &AnyConnection, database: &DatabaseName) -> laravel::Result<bool> {
    let name = database.0.as_str();
    let found = if server.driver() == Driver::Postgres {
        db::query!(
            server,
            "SELECT datname::text FROM pg_database WHERE datname = {name}"
        )
    } else {
        db::query!(
            server,
            "SELECT CAST(schema_name AS CHAR) FROM information_schema.schemata \
             WHERE schema_name = {name}"
        )
    };

    Ok(!found.select_as::<String>().await?.is_empty())
}

pub(crate) async fn destroy<T>(
    unlocked: Unlocked,
    tenant: &Tenant,
    first: impl Future<Output = laravel::Result<()>>,
    then: impl Future<Output = laravel::Result<T>>,
) -> laravel::Result<T> {
    if tenant::central_connection().is_none() {
        first.await?;
        return then.await;
    }
    let name = register(tenant).await?;
    let manager = db::manager();
    let connection = manager.connection(&name)?;
    manager.remove_connection(&name);

    let dropped = async {
        first.await?;
        drop_database(&connection).await?;
        then.await
    };
    let dropped = Box::pin(with_the_lock_of_0_1(&connection, dropped));
    in_one_process(unlocked, &connection, dropped).await
}

pub(crate) async fn when_migrated<T>(
    unlocked: Unlocked,
    tenant: &Tenant,
    then: impl Future<Output = laravel::Result<T>>,
) -> laravel::Result<T> {
    if tenant::central_connection().is_none() {
        return then.await;
    }
    let name = register(tenant).await?;
    let connection = db::manager().connection(&name)?;

    let checked = async {
        if !has_each_migration(&connection).await? {
            return Err(Error::Unmigrated {
                id: tenant.id.clone(),
            }
            .into());
        }
        then.await
    };
    let checked = Box::pin(with_the_lock_of_0_1(&connection, checked));
    in_one_process(unlocked, &connection, checked).await
}

async fn has_each_migration(registered: &AnyConnection) -> laravel::Result<bool> {
    let config = laravel::config();
    let migrations = config
        .get::<Tenancy>()
        .and_then(|tenancy| tenancy.database.as_ref())
        .map(|database| &database.migrations)
        .ok_or(Error::NoTenantDatabase)?;
    if let Some((server, database)) = server(registered)? {
        let found = found(&server, &database).await;
        server.close().await;
        if !found? {
            return Ok(false);
        }
    }

    let the_connection_owns_an_sqlite_database = registered.driver() == Driver::Sqlite;
    let reads_outside_a_test_transaction = if the_connection_owns_an_sqlite_database {
        None
    } else {
        Some(db::manager().connect(registered.configuration().clone())?)
    };
    let migrator = Migrator {
        connection: reads_outside_a_test_transaction
            .clone()
            .unwrap_or_else(|| registered.clone()),
        migrations,
    };
    let ran = migrator.ran().await;
    if let Some(connection) = reads_outside_a_test_transaction {
        connection.close().await;
    }
    let ran = ran?;

    Ok(migrations
        .by_name()
        .keys()
        .all(|name| ran.iter().any(|ran| ran.name == *name)))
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
