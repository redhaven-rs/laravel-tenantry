//! The guard that stops a query on a tenant table before it reaches the database, unless the
//! query filters on the tenant.

use std::ops::ControlFlow;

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

const TENANT_COLUMN: &str = "tenant_id";
const KEY: &str = "id";

enum Violation {
    Query(String),
    Insert(String),
    Unchecked(String),
}

pub(crate) struct Guard {
    tables: Vec<String>,
}

impl Guard {
    pub(crate) fn new(tables: Vec<String>) -> Self {
        Self { tables }
    }

    pub(crate) fn check(&self, query: &QueryInfo) -> laravel::Result<()> {
        let scope = Scope::current();
        if matches!(scope, Some(Scope::Central)) {
            return Ok(());
        }
        let location = query.location;
        Err(match (self.violation(query.driver, &query.sql), scope) {
            (None, _) => return Ok(()),
            (
                Some(
                    Violation::Query(table)
                    | Violation::Insert(table)
                    | Violation::Unchecked(table),
                ),
                None,
            ) => Error::Outside { table, location },
            (Some(Violation::Query(table)), _) => Error::Unscoped { table, location },
            (Some(Violation::Insert(table)), _) => Error::UnscopedInsert { table, location },
            (Some(Violation::Unchecked(table)), _) => Error::Unchecked { table, location },
        }
        .into())
    }

    fn violation(&self, driver: Driver, sql: &str) -> Option<Violation> {
        // A statement can't use a table it doesn't name, so most statements skip the parser.
        let lowercase = sql.to_ascii_lowercase();
        let named = self
            .tables
            .iter()
            .find(|table| lowercase.contains(&table.to_ascii_lowercase()))?;
        let dialect: Box<dyn Dialect> = match driver {
            Driver::Postgres => Box::new(PostgreSqlDialect {}),
            Driver::MySql | Driver::MariaDb => Box::new(MySqlDialect {}),
            Driver::Sqlite => Box::new(SQLiteDialect {}),
        };
        let Ok(statements) = Parser::parse_sql(dialect.as_ref(), sql) else {
            return Some(Violation::Unchecked(named.clone()));
        };
        let mut checker = Checker {
            tables: &self.tables,
            named,
        };
        match statements.visit(&mut checker) {
            ControlFlow::Break(violation) => Some(violation),
            ControlFlow::Continue(()) => None,
        }
    }
}

struct Checker<'a> {
    tables: &'a [String],
    /// The first tenant table the statement's text names.
    named: &'a str,
}

/// A table in a `from` clause, with the conditions of the join that brought it in.
struct Source<'a> {
    name: &'a ObjectName,
    alias: Option<&'a Ident>,
    on: Option<&'a Expr>,
}

impl Visitor for Checker<'_> {
    type Break = Violation;

    fn pre_visit_statement(&mut self, statement: &Statement) -> ControlFlow<Violation> {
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
            _ => ControlFlow::Break(Violation::Unchecked(self.named.to_owned())),
        }
    }

    fn pre_visit_select(&mut self, select: &Select) -> ControlFlow<Violation> {
        self.scoped(&select.from, select.selection.as_ref(), false)
    }
}

impl Checker<'_> {
    fn insert(&self, insert: &Insert) -> ControlFlow<Violation> {
        let TableObject::TableName(name) = &insert.table else {
            return ControlFlow::Continue(());
        };
        match self.tenant_table(name) {
            Some(table)
                if !insert
                    .columns
                    .iter()
                    .any(|column| last(column).is_some_and(is(TENANT_COLUMN))) =>
            {
                ControlFlow::Break(Violation::Insert(table.to_owned()))
            }
            _ => ControlFlow::Continue(()),
        }
    }

    fn update(&self, update: &Update) -> ControlFlow<Violation> {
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

    fn delete(&self, delete: &Delete) -> ControlFlow<Violation> {
        let (FromTable::WithFromKeyword(tables) | FromTable::WithoutKeyword(tables)) = &delete.from;
        self.scoped(
            tables.iter().chain(delete.using.iter().flatten()),
            delete.selection.as_ref(),
            true,
        )
    }

    /// Checks that each tenant table in `from` has a `tenant_id = value` condition that `selection`
    /// or the table's own join ANDs at its top level.
    ///
    /// A write to one row by its key passes without it, because that is how a model that was
    /// already read saves and deletes itself.
    fn scoped<'a>(
        &self,
        from: impl IntoIterator<Item = &'a TableWithJoins>,
        selection: Option<&Expr>,
        write: bool,
    ) -> ControlFlow<Violation> {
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
            let pinned = |column| {
                conjuncts(selection)
                    .chain(conjuncts(source.on))
                    .any(|condition| pins(condition, column, source, sole))
            };
            if !pinned(TENANT_COLUMN) && !(write && pinned(KEY)) {
                return ControlFlow::Break(Violation::Query(table.to_owned()));
            }
        }

        ControlFlow::Continue(())
    }

    fn tenant_table(&self, name: &ObjectName) -> Option<&str> {
        let name = last(name)?;
        self.tables
            .iter()
            .find(|table| table.eq_ignore_ascii_case(name))
            .map(String::as_str)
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
                && table[table.len() - qualifiers.len()..]
                    .iter()
                    .zip(qualifiers)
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

fn is(expected: &str) -> impl Fn(&str) -> bool {
    move |name| name.eq_ignore_ascii_case(expected)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stopped(driver: Driver, sql: &str) -> bool {
        Guard::new(vec!["projects".into()])
            .violation(driver, sql)
            .is_some()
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
