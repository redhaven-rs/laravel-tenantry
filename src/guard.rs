//! The guard that stops a query on a tenant table before it reaches the database, unless the
//! query filters on the tenant.

use std::collections::HashMap;
use std::ops::ControlFlow;
use std::panic::Location;
use std::sync::{Mutex, PoisonError};

use laravel::db::{Driver, QueryInfo};
use sqlparser::ast::{
    BinaryOperator, Delete, Expr, FromTable, Ident, Insert, JoinConstraint, JoinOperator,
    ObjectName, ObjectNamePart, Select, Statement, TableFactor, TableObject, TableWithJoins,
    Update, UpdateTableFromKind, Visit, Visitor,
};
use sqlparser::dialect::{Dialect, MySqlDialect, PostgreSqlDialect, SQLiteDialect};
use sqlparser::parser::Parser;

use crate::Error;
use crate::tenant::Scope;

/// A table of the application's database whose rows belong to a tenant, for
/// [`TenantryServiceProvider::tenant_table`](crate::TenantryServiceProvider::tenant_table).
///
/// The tenant's ID is in the `tenant_id` column and the key is the `id` column, unless the table
/// names others:
///
/// ```
/// use laravel_tenantry::TenantTable;
///
/// TenantTable::new("documents").column("team_id").key("uuid");
/// ```
#[derive(Clone, Debug)]
pub struct TenantTable {
    name: String,
    column: String,
    key: String,
}

impl TenantTable {
    /// The tenant table `name`, with the tenant column `tenant_id` and the key `id`.
    #[must_use]
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            column: "tenant_id".to_owned(),
            key: "id".to_owned(),
        }
    }

    /// Names the column that holds the tenant's ID.
    #[must_use]
    pub fn column(mut self, column: impl Into<String>) -> Self {
        self.column = column.into();
        self
    }

    /// Names the key column, which is the field that the model marks with `#[key]`.
    #[must_use]
    pub fn key(mut self, key: impl Into<String>) -> Self {
        self.key = key.into();
        self
    }
}

impl From<&str> for TenantTable {
    fn from(name: &str) -> Self {
        Self::new(name)
    }
}

impl From<String> for TenantTable {
    fn from(name: String) -> Self {
        Self::new(name)
    }
}

enum Violation {
    Query,
    Insert,
    Unchecked,
}

/// What a statement did wrong, and the tenant table that it did it to.
type Stopped<'a> = (Violation, &'a TenantTable);

pub(crate) struct Guard {
    tables: Vec<TenantTable>,
    /// The places in the code that inserted into a tenant table on MySQL, with the position of
    /// the table.
    inserts: Mutex<HashMap<&'static Location<'static>, usize>>,
}

impl Guard {
    pub(crate) fn new(tables: Vec<TenantTable>) -> Self {
        Self {
            tables,
            inserts: Mutex::default(),
        }
    }

    pub(crate) fn check(&self, query: &QueryInfo) -> laravel::Result<()> {
        let scope = Scope::current();
        if matches!(scope, Some(Scope::Central)) {
            return Ok(());
        }
        // MySQL returns no inserted row. So the framework reads a new model back by its key, from
        // the place in the code that inserted it. No other read comes from the place of an insert.
        let inserts = || self.inserts.lock().unwrap_or_else(PoisonError::into_inner);
        let created = match query.driver {
            Driver::MySql => inserts()
                .get(query.location)
                .and_then(|&table| self.tables.get(table)),
            _ => None,
        };
        let (violation, table) = match self.inspect(query.driver, &query.sql, created) {
            Ok(Some(table)) if query.driver == Driver::MySql => {
                inserts().insert(query.location, table);
                return Ok(());
            }
            Ok(_) => return Ok(()),
            Err(stopped) => stopped,
        };
        let location = query.location;
        let (table, column) = (table.name.clone(), table.column.clone());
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

    /// Checks `sql`, and returns the position of the tenant table that it inserts into. `created`
    /// is the tenant table whose new row the statement can read back by its key.
    fn inspect<'a>(
        &'a self,
        driver: Driver,
        sql: &str,
        created: Option<&'a TenantTable>,
    ) -> Result<Option<usize>, Stopped<'a>> {
        // A statement can't use a table it doesn't name, so most statements skip the parser.
        let lowercase = sql.to_ascii_lowercase();
        let Some(named) = self
            .tables
            .iter()
            .find(|table| lowercase.contains(&table.name.to_ascii_lowercase()))
        else {
            return Ok(None);
        };
        let dialect: Box<dyn Dialect> = match driver {
            Driver::Postgres => Box::new(PostgreSqlDialect {}),
            Driver::MySql | Driver::MariaDb => Box::new(MySqlDialect {}),
            Driver::Sqlite => Box::new(SQLiteDialect {}),
        };
        let Ok(statements) = Parser::parse_sql(dialect.as_ref(), sql) else {
            return Err((Violation::Unchecked, named));
        };
        let mut checker = Checker {
            tables: &self.tables,
            named,
            created,
            inserted: None,
        };
        match statements.visit(&mut checker) {
            ControlFlow::Break(stopped) => Err(stopped),
            ControlFlow::Continue(()) => Ok(checker.inserted),
        }
    }
}

struct Checker<'a> {
    tables: &'a [TenantTable],
    /// The first tenant table the statement's text names.
    named: &'a TenantTable,
    /// The tenant table whose new row the statement can read back by its key.
    created: Option<&'a TenantTable>,
    /// The position of the tenant table that the statement inserts into.
    inserted: Option<usize>,
}

/// A table in a `from` clause, with the conditions of the join that brought it in.
struct Source<'a> {
    name: &'a ObjectName,
    alias: Option<&'a Ident>,
    on: Option<&'a Expr>,
}

impl<'a> Visitor for Checker<'a> {
    type Break = Stopped<'a>;

    fn pre_visit_statement(&mut self, statement: &Statement) -> ControlFlow<Stopped<'a>> {
        match statement {
            // `pre_visit_select` checks each select of a query, and of every statement below.
            Statement::Query(_)
            | Statement::CreateTable(_)
            | Statement::CreateIndex(_)
            | Statement::AlterTable(_)
            | Statement::Drop { .. }
            | Statement::Pragma { .. } => ControlFlow::Continue(()),
            Statement::Insert(insert) => self.insert(insert),
            Statement::Update(update) => self.update(update),
            Statement::Delete(delete) => self.delete(delete),
            _ => ControlFlow::Break((Violation::Unchecked, self.named)),
        }
    }

    fn pre_visit_select(&mut self, select: &Select) -> ControlFlow<Stopped<'a>> {
        self.scoped(&select.from, select.selection.as_ref(), false)
    }
}

impl<'a> Checker<'a> {
    fn insert(&mut self, insert: &Insert) -> ControlFlow<Stopped<'a>> {
        let TableObject::TableName(name) = &insert.table else {
            return ControlFlow::Continue(());
        };
        let Some(table) = self.tenant_table(name) else {
            return ControlFlow::Continue(());
        };
        let columns = &insert.columns;
        if !columns
            .iter()
            .any(|column| last(column).is_some_and(is(&table.column)))
        {
            return ControlFlow::Break((Violation::Insert, table));
        }
        self.inserted = self
            .tables
            .iter()
            .position(|other| std::ptr::eq(other, table));

        ControlFlow::Continue(())
    }

    fn update(&self, update: &Update) -> ControlFlow<Stopped<'a>> {
        let from = match &update.from {
            Some(
                UpdateTableFromKind::BeforeSet(tables) | UpdateTableFromKind::AfterSet(tables),
            ) => tables.as_slice(),
            None => &[],
        };
        self.scoped(
            std::iter::once(&update.table).chain(from),
            update.selection.as_ref(),
            true,
        )
    }

    fn delete(&self, delete: &Delete) -> ControlFlow<Stopped<'a>> {
        let (FromTable::WithFromKeyword(tables) | FromTable::WithoutKeyword(tables)) = &delete.from;
        self.scoped(
            tables.iter().chain(delete.using.iter().flatten()),
            delete.selection.as_ref(),
            true,
        )
    }

    /// Checks that each tenant table in `from` has a condition that pins its tenant column to a
    /// value, and that `selection` or the table's own join ANDs at its top level.
    ///
    /// A write to one row by its key passes without it, because that is how a model that was
    /// already read saves and deletes itself. So does the read of a new row of `created`.
    fn scoped<'s>(
        &self,
        from: impl IntoIterator<Item = &'s TableWithJoins>,
        selection: Option<&Expr>,
        write: bool,
    ) -> ControlFlow<Stopped<'a>> {
        let mut sources = Vec::new();
        let mut others = 0;
        for table in from {
            collect(table, &mut sources, &mut others);
        }
        let sole = sources.len() + others == 1;
        for source in &sources {
            let Some(table) = self.tenant_table(source.name) else {
                continue;
            };
            let pinned = |column: &str| {
                conjuncts(selection)
                    .chain(conjuncts(source.on))
                    .any(|condition| pins(condition, column, source, sole))
            };
            let by_key = write
                || self
                    .created
                    .is_some_and(|created| std::ptr::eq(created, table));
            if !(pinned(&table.column) || (by_key && pinned(&table.key))) {
                return ControlFlow::Break((Violation::Query, table));
            }
        }

        ControlFlow::Continue(())
    }

    fn tenant_table(&self, name: &ObjectName) -> Option<&'a TenantTable> {
        let name = last(name)?;
        self.tables
            .iter()
            .find(|table| table.name.eq_ignore_ascii_case(name))
    }
}

/// Adds the tables of `table` and its joins to `sources`, and counts every other source, such as a
/// subquery, in `others`.
fn collect<'a>(table: &'a TableWithJoins, sources: &mut Vec<Source<'a>>, others: &mut usize) {
    let mut add = |factor: &'a TableFactor, on| match factor {
        TableFactor::Table { name, alias, .. } => sources.push(Source {
            name,
            alias: alias.as_ref().map(|alias| &alias.name),
            on,
        }),
        TableFactor::NestedJoin {
            table_with_joins, ..
        } => collect(table_with_joins, sources, others),
        _ => *others += 1,
    };
    add(&table.relation, None);
    for join in &table.joins {
        // Only these joins drop the rows of the joined table that fail the join's conditions.
        let on = match &join.join_operator {
            JoinOperator::Join(JoinConstraint::On(on))
            | JoinOperator::Inner(JoinConstraint::On(on))
            | JoinOperator::Left(JoinConstraint::On(on))
            | JoinOperator::LeftOuter(JoinConstraint::On(on)) => Some(on),
            _ => None,
        };
        add(&join.relation, on);
    }
}

/// The conditions that `expr` ANDs together at its top level.
fn conjuncts<'a>(expr: Option<&'a Expr>) -> Box<dyn Iterator<Item = &'a Expr> + 'a> {
    match expr {
        None => Box::new(std::iter::empty()),
        Some(Expr::Nested(inner)) => conjuncts(Some(inner)),
        Some(Expr::BinaryOp {
            left,
            op: BinaryOperator::And,
            right,
        }) => Box::new(conjuncts(Some(left)).chain(conjuncts(Some(right)))),
        Some(expr) => Box::new(std::iter::once(expr)),
    }
}

/// Whether `condition` compares `source`'s `column` with a value for equality.
fn pins(condition: &Expr, column: &str, source: &Source<'_>, sole: bool) -> bool {
    let Expr::BinaryOp {
        left,
        op: BinaryOperator::Eq,
        right,
    } = condition
    else {
        return false;
    };
    [(left, right), (right, left)]
        .into_iter()
        .any(|(side, value)| {
            matches!(**value, Expr::Value(_)) && refers(side, column, source, sole)
        })
}

/// Whether `expr` is `source`'s `column`. An unqualified column counts only when `source` is the
/// only source of its query.
fn refers(expr: &Expr, column: &str, source: &Source<'_>, sole: bool) -> bool {
    let (qualifiers, name) = match expr {
        Expr::Identifier(name) => (&[][..], name),
        Expr::CompoundIdentifier(idents) => match idents.split_last() {
            Some((name, qualifiers)) => (qualifiers, name),
            None => return false,
        },
        _ => return false,
    };
    if !name.value.eq_ignore_ascii_case(column) {
        return false;
    }
    match (qualifiers, source.alias) {
        ([], _) => sole,
        ([qualifier], Some(alias)) => qualifier.value.eq_ignore_ascii_case(&alias.value),
        (_, Some(_)) => false,
        (qualifiers, None) => {
            let table: Vec<&str> = source.name.0.iter().filter_map(part).collect();
            table.len() == source.name.0.len()
                && table.len() >= qualifiers.len()
                && table
                    .iter()
                    .rev()
                    .zip(qualifiers.iter().rev())
                    .all(|(table, qualifier)| table.eq_ignore_ascii_case(&qualifier.value))
        }
    }
}

fn last(name: &ObjectName) -> Option<&str> {
    name.0.last().and_then(part)
}

fn part(part: &ObjectNamePart) -> Option<&str> {
    match part {
        ObjectNamePart::Identifier(ident) => Some(&ident.value),
        ObjectNamePart::Function(_) => None,
    }
}

fn is(expected: &str) -> impl Fn(&str) -> bool + '_ {
    move |name| name.eq_ignore_ascii_case(expected)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn renamed() -> Guard {
        let projects = TenantTable::new("projects").column("team_id").key("uuid");
        Guard::new(vec![projects])
    }

    /// Checks `sql` as it is, and again on a table that names its own columns.
    fn stopped(driver: Driver, sql: &str) -> bool {
        let stopped = Guard::new(vec!["projects".into()])
            .inspect(driver, sql, None)
            .is_err();
        let sql = sql
            .replace("tenant_id", "team_id")
            .replace("`id`", "`uuid`")
            .replace(r#""id""#, r#""uuid""#);
        assert_eq!(
            renamed().inspect(driver, &sql, None).is_err(),
            stopped,
            "{sql}"
        );
        stopped
    }

    #[test]
    fn statements_that_filter_on_the_tenant_pass() {
        for (driver, sql) in [
            (
                Driver::Sqlite,
                "select `projects`.* from `projects` where `projects`.`tenant_id` = ?",
            ),
            (
                Driver::Sqlite,
                "select * from projects where name = ? and (tenant_id = ? and id > ?)",
            ),
            (
                Driver::Postgres,
                r#"select * from "public"."projects" where "projects"."tenant_id" = $1"#,
            ),
            (
                Driver::Postgres,
                r#"select * from "projects" as "p" where $1 = "p"."tenant_id""#,
            ),
            (
                Driver::MySql,
                "update `projects` set `name` = ? where `projects`.`tenant_id` = ? and `name` = ?",
            ),
            (
                Driver::MySql,
                "delete from `projects` where `tenant_id` = ?",
            ),
            (
                Driver::Postgres,
                r#"insert into "projects" ("tenant_id", "name") values ($1, $2)"#,
            ),
            (
                Driver::Postgres,
                r#"select * from "users" inner join "projects" on "projects"."user_id" = "users"."id" and "projects"."tenant_id" = $1"#,
            ),
            (
                Driver::Sqlite,
                "select * from users where exists (select * from projects where projects.user_id = users.id and projects.tenant_id = ?)",
            ),
            // A subquery in `from` is checked as a query of its own.
            (
                Driver::Sqlite,
                "select * from (select * from projects where tenant_id = ?) as ours",
            ),
        ] {
            assert!(!stopped(driver, sql), "{sql}");
        }
    }

    #[test]
    fn statements_that_leave_out_the_tenant_are_stopped() {
        for (driver, sql) in [
            (Driver::Sqlite, "select * from `projects`"),
            (
                Driver::Sqlite,
                "select * from `projects` where `projects`.`id` = ?",
            ),
            (
                Driver::Postgres,
                r#"select * from "projects" where "tenant_id" = $1 or "name" = $2"#,
            ),
            (
                Driver::Postgres,
                r#"select * from "projects" where "tenant_id" = "user_id""#,
            ),
            (
                Driver::Postgres,
                r#"select * from "projects" as "p" where "projects"."tenant_id" = $1"#,
            ),
            (
                Driver::MySql,
                "update `projects` set `name` = ? where `name` = ?",
            ),
            (Driver::MySql, "delete from `projects`"),
            (
                Driver::Postgres,
                r#"insert into "projects" ("name") values ($1)"#,
            ),
            (Driver::Postgres, r#"truncate table "projects""#),
            (
                Driver::Sqlite,
                "select * from users inner join projects on projects.user_id = users.id",
            ),
            // The join's own condition doesn't narrow the rows of the table on the other side.
            (
                Driver::Sqlite,
                "select * from projects left join users on users.id = projects.user_id and projects.tenant_id = ?",
            ),
            // A column of another table doesn't narrow the rows of this one.
            (
                Driver::Sqlite,
                "select * from projects, users where users.tenant_id = ?",
            ),
            // The guard doesn't read the columns of a subquery, so an unqualified column might be
            // one of them.
            (
                Driver::Sqlite,
                "select * from projects, (select 1) as one where tenant_id = ?",
            ),
            // A table in parentheses is still a source of the query.
            (
                Driver::Sqlite,
                "select * from (projects inner join users on users.id = projects.user_id)",
            ),
            // A table of the same name in another schema is another table.
            (
                Driver::Postgres,
                r#"select * from "projects" where "other"."projects"."tenant_id" = $1"#,
            ),
            // The tenant condition is on one use of the table but not the other.
            (
                Driver::Sqlite,
                "select * from projects where tenant_id = ? and id in (select parent_id from projects)",
            ),
            (
                Driver::Sqlite,
                "select * from users where exists (select * from projects where projects.user_id = users.id)",
            ),
            (
                Driver::Postgres,
                r#"select * from "users" union select * from "projects""#,
            ),
            (Driver::Sqlite, "this is not sql about projects"),
        ] {
            assert!(stopped(driver, sql), "{sql}");
        }
    }

    #[test]
    fn a_write_to_one_row_by_its_key_passes() {
        assert!(!stopped(
            Driver::Sqlite,
            "update `projects` set `name` = ? where `projects`.`id` = ?"
        ));
        assert!(!stopped(
            Driver::Postgres,
            r#"delete from "projects" where "projects"."id" = $1"#
        ));
    }

    #[test]
    fn only_the_row_that_was_created_is_read_back_by_its_key() {
        let guard = Guard::new(vec!["projects".into(), "tasks".into()]);
        let created =
            |table: usize, sql| guard.inspect(Driver::MySql, sql, Some(&guard.tables[table]));
        let insert = "insert into `tasks` (`tenant_id`, `name`) values (?, ?)";
        let read = "select `projects`.* from `projects` where `projects`.`id` = ? limit 1";

        assert!(matches!(
            guard.inspect(Driver::MySql, insert, None),
            Ok(Some(1))
        ));
        assert!(guard.inspect(Driver::MySql, read, None).is_err());
        assert!(matches!(created(0, read), Ok(None)));
        assert!(created(1, read).is_err());
        for sql in [
            "select * from `projects`",
            "select * from `projects` where `id` > ?",
            "select * from `projects` where `id` = ? union select * from `projects`",
            "select * from `projects` where `id` = ? or `id` = ?",
        ] {
            assert!(created(0, sql).is_err(), "{sql}");
        }
    }

    #[test]
    fn a_table_with_its_own_columns_ignores_the_default_names() {
        for sql in [
            "select * from projects where tenant_id = ?",
            "update projects set name = ? where id = ?",
            "insert into projects (tenant_id, name) values (?, ?)",
        ] {
            assert!(
                renamed().inspect(Driver::Sqlite, sql, None).is_err(),
                "{sql}"
            );
        }
    }

    #[test]
    fn statements_on_other_tables_and_schema_changes_pass() {
        for sql in [
            "select * from users",
            "delete from users",
            "not sql at all",
            "create table projects (id integer primary key, tenant_id integer not null)",
            "alter table projects add column archived_at text",
            "create index projects_tenant_id_index on projects (tenant_id)",
            "drop table projects",
        ] {
            assert!(!stopped(Driver::Sqlite, sql), "{sql}");
        }
    }
}
