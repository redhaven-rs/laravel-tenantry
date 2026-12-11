//! The guard on each statement: the check of `laravel_tenantry_guard`, in the scope of the work
//! that sends the statement.

use laravel::db::{self, QueryInfo};
use laravel_tenantry_guard::{Driver, Stopped, Violation};
pub use laravel_tenantry_guard::{Guard, TenantTable};

use crate::Error;
use crate::tenant::Scope;

/// Checks `query`, unless central work sends it.
pub(crate) fn check(guard: &Guard, query: &QueryInfo) -> laravel::Result<()> {
    let scope = Scope::current();
    if matches!(scope, Some(Scope::Central)) {
        return Ok(());
    }
    let driver = match query.driver {
        db::Driver::Sqlite => Driver::Sqlite,
        db::Driver::Postgres => Driver::Postgres,
        db::Driver::MySql => Driver::MySql,
        db::Driver::MariaDb => Driver::MariaDb,
    };
    let Err(Stopped {
        violation,
        table,
        column,
    }) = guard.check(driver, &query.sql, query.location)
    else {
        return Ok(());
    };

    let location = query.location;
    Err(match (violation, scope) {
        (_, None) => Error::Outside { table, location },
        (Violation::Query, _) => Error::Unscoped {
            table,
            column,
            location,
        },
        (Violation::Insert, _) => Error::UnscopedInsert {
            table,
            column,
            location,
        },
        (Violation::Unchecked, _) => Error::Unchecked { table, location },
    }
    .into())
}
