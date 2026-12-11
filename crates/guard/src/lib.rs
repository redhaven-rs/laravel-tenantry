//! The SQL check of `laravel-tenantry`. It stops a statement on a tenant table unless the
//! statement filters on the tenant.
//!
//! The crate knows SQL and the tenant tables, and nothing of tenants or of the framework. So the
//! compiler keeps the rest of `laravel-tenantry` out of it.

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

use std::collections::HashMap;
use std::ops::ControlFlow;
use std::panic::Location;
use std::sync::{Mutex, PoisonError};

use sqlparser::ast::{
    BinaryOperator, Delete, Expr, FromTable, Ident, Insert, JoinConstraint, JoinOperator,
    ObjectName, ObjectNamePart, Select, Statement, TableFactor, TableObject, TableWithJoins,
    Update, UpdateTableFromKind, Visit, Visitor,
};
use sqlparser::dialect::{Dialect, MySqlDialect, PostgreSqlDialect, SQLiteDialect};
use sqlparser::parser::Parser;

/// The database whose SQL a statement is written in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Driver {
    /// SQLite.
    Sqlite,
    /// PostgreSQL.
    Postgres,
    /// MySQL. After an insert, the code that inserted can read the new row back by its key.
    MySql,
    /// MariaDB, whose SQL is MySQL's.
    MariaDb,
}

/// A table of the application's database whose rows belong to a tenant.
///
/// The tenant's ID is in the `tenant_id` column and the key is the `id` column, unless the table
/// names others:
///
/// ```
/// use laravel_tenantry_guard::TenantTable;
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

/// What a statement did wrong.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Violation {
    /// It reads or writes rows of a tenant table without the tenant condition.
    Query,
    /// It inserts into a tenant table without the tenant column.
    Insert,
    /// It names a tenant table, and the guard can't parse it.
    Unchecked,
}

/// A statement that the guard stopped: what it did wrong, and to which tenant table.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Stopped {
    /// What the statement did wrong.
    pub violation: Violation,
    /// The tenant table.
    pub table: String,
    /// The tenant column of the table.
    pub column: String,
}

/// What a statement did wrong, and the tenant table that it did it to.
type Stop<'a> = (Violation, &'a TenantTable);

/// Checks each statement against the tenant tables.
pub struct Guard {
    tables: Vec<TenantTable>,
    /// The places in the code that inserted into a tenant table on MySQL, with the position of
    /// the table.
    inserts: Mutex<HashMap<&'static Location<'static>, usize>>,
}

impl Guard {
    /// A guard of the tenant tables `tables`.
    #[must_use]
    pub fn new(tables: Vec<TenantTable>) -> Self {
        Self {
            tables,
            inserts: Mutex::default(),
        }
    }

    /// Checks `sql`, which the code at `location` sends to a database of `driver`.
    ///
    /// # Errors
    ///
    /// Returns what the statement did wrong, and the tenant table that it did it to.
    pub fn check(
        &self,
        driver: Driver,
        sql: &str,
        location: &'static Location<'static>,
    ) -> Result<(), Stopped> {
        let inserts = || self.inserts.lock().unwrap_or_else(PoisonError::into_inner);
        let created = match driver {
            Driver::MySql => inserts()
                .get(location)
                .and_then(|&table| self.tables.get(table)),
            _ => None,
        };
        match self.inspect(driver, sql, created) {
            Ok(Some(table)) if driver == Driver::MySql => {
                inserts().insert(location, table);
                Ok(())
            }
            Ok(_) => Ok(()),
            Err((violation, table)) => Err(Stopped {
                violation,
                table: table.name.clone(),
                column: table.column.clone(),
            }),
        }
    }

    /// Checks `sql`, and returns the position of the tenant table that it inserts into. `created`
    /// is the tenant table whose new row the statement can read back by its key.
    fn inspect<'a>(
        &'a self,
        driver: Driver,
        sql: &str,
        created: Option<&'a TenantTable>,
    ) -> Result<Option<usize>, Stop<'a>> {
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
    type Break = Stop<'a>;

    fn pre_visit_statement(&mut self, statement: &Statement) -> ControlFlow<Stop<'a>> {
        match statement {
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

    fn pre_visit_select(&mut self, select: &Select) -> ControlFlow<Stop<'a>> {
        self.scoped(&select.from, select.selection.as_ref(), false)
    }
}

impl<'a> Checker<'a> {
    fn insert(&mut self, insert: &Insert) -> ControlFlow<Stop<'a>> {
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

    fn update(&self, update: &Update) -> ControlFlow<Stop<'a>> {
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

    fn delete(&self, delete: &Delete) -> ControlFlow<Stop<'a>> {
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
    ) -> ControlFlow<Stop<'a>> {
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
    #[test]
    fn a_subquery_in_from_is_checked_as_a_query_of_its_own() {
        assert!(!stopped(
            Driver::Sqlite,
            "select * from (select * from projects where tenant_id = ?) as ours",
        ));
    }

    #[test]
    fn a_join_condition_doesnt_narrow_the_table_on_the_other_side() {
        assert!(stopped(
            Driver::Sqlite,
            "select * from projects left join users on users.id = projects.user_id and projects.tenant_id = ?",
        ));
    }

    #[test]
    fn a_column_of_another_table_doesnt_narrow_this_one() {
        assert!(stopped(
            Driver::Sqlite,
            "select * from projects, users where users.tenant_id = ?",
        ));
    }

    #[test]
    fn an_unqualified_column_beside_a_subquery_doesnt_narrow_the_table() {
        assert!(stopped(
            Driver::Sqlite,
            "select * from projects, (select 1) as one where tenant_id = ?",
        ));
    }

    #[test]
    fn a_table_in_parentheses_is_still_a_source() {
        assert!(stopped(
            Driver::Sqlite,
            "select * from (projects inner join users on users.id = projects.user_id)",
        ));
    }

    #[test]
    fn a_table_of_the_same_name_in_another_schema_is_another_table() {
        assert!(stopped(
            Driver::Postgres,
            r#"select * from "projects" where "other"."projects"."tenant_id" = $1"#,
        ));
    }

    #[test]
    fn each_use_of_a_table_needs_the_tenant_condition() {
        assert!(stopped(
            Driver::Sqlite,
            "select * from projects where tenant_id = ? and id in (select parent_id from projects)",
        ));
    }

    /// Statements from a grammar whose verdict the test knows, and text from no grammar at all.
    mod generated {
        use proptest::prelude::*;

        use super::*;

        const DRIVERS: [Driver; 4] = [
            Driver::Sqlite,
            Driver::Postgres,
            Driver::MySql,
            Driver::MariaDb,
        ];

        /// How a condition names the table of its column.
        #[derive(Clone, Copy, Debug)]
        enum Qualifier {
            None,
            Table,
            Alias,
            Other,
        }

        impl Qualifier {
            /// Whether a column with this qualifier is a column of the statement's one table.
            fn refers(self, alias: bool) -> bool {
                match self {
                    Self::None => true,
                    Self::Table => !alias,
                    Self::Alias => alias,
                    Self::Other => false,
                }
            }
        }

        #[derive(Clone, Copy, Debug)]
        enum Value {
            Number,
            Text,
            Placeholder,
        }

        /// Conditions that compare a column without pinning it to a value.
        const LOOSE: [&str; 10] = [
            "{q}tenant_id <> {v}",
            "{q}tenant_id > {v}",
            "{q}tenant_id IN ({v}, {v})",
            "{q}tenant_id = {q}user_id",
            "{q}tenant_id IS NULL",
            "{q}tenant_id = {v} + 1",
            "{q}name = {v}",
            "{q}id > {v}",
            "1 = 1",
            "name = 'projects'",
        ];

        #[derive(Clone, Copy, Debug)]
        enum Atom {
            /// The tenant column equals a value.
            Tenant(Qualifier, Value, bool),
            /// The key equals a value.
            Key(Qualifier, Value, bool),
            Loose(usize, Qualifier, Value),
        }

        #[derive(Clone, Debug)]
        enum Condition {
            Atom(Atom),
            Nested(Box<Condition>),
            Not(Box<Condition>),
            And(Box<Condition>, Box<Condition>),
            Or(Box<Condition>, Box<Condition>),
        }

        impl Condition {
            /// The conditions that the condition ANDs together at its top level.
            fn conjuncts(&self) -> Vec<&Self> {
                match self {
                    Self::Nested(inner) => inner.conjuncts(),
                    Self::And(left, right) => [left.conjuncts(), right.conjuncts()].concat(),
                    _ => vec![self],
                }
            }
        }

        #[derive(Clone, Debug)]
        enum Kind {
            Select { alias: bool },
            Update,
            Delete,
            Insert(Vec<&'static str>),
        }

        #[derive(Clone, Debug)]
        struct Statement {
            driver: Driver,
            quoted: bool,
            tenant: bool,
            kind: Kind,
            condition: Option<Condition>,
        }

        impl Statement {
            /// Whether the guard should let the statement through.
            fn passes(&self) -> bool {
                let (write, alias) = match &self.kind {
                    _ if !self.tenant => return true,
                    Kind::Insert(columns) => return columns.contains(&"tenant_id"),
                    Kind::Select { alias } => (false, *alias),
                    Kind::Update | Kind::Delete => (true, false),
                };
                let pins = |condition: &&Condition| match condition {
                    Condition::Atom(Atom::Tenant(qualifier, ..)) => qualifier.refers(alias),
                    Condition::Atom(Atom::Key(qualifier, ..)) => write && qualifier.refers(alias),
                    _ => false,
                };

                self.condition
                    .as_ref()
                    .is_some_and(|condition| condition.conjuncts().iter().any(pins))
            }

            fn ident(&self, name: &str) -> String {
                match (self.quoted, self.driver) {
                    (false, _) => name.to_owned(),
                    (true, Driver::MySql | Driver::MariaDb | Driver::Sqlite) => format!("`{name}`"),
                    (true, Driver::Postgres) => format!(r#""{name}""#),
                }
            }

            fn table(&self) -> String {
                self.ident(if self.tenant { "projects" } else { "users" })
            }

            fn value(&self, value: Value) -> &'static str {
                match (value, self.driver) {
                    (Value::Number, _) => "1",
                    (Value::Text, _) => "'acme'",
                    (Value::Placeholder, Driver::Postgres) => "$1",
                    (Value::Placeholder, _) => "?",
                }
            }

            fn atom(&self, atom: Atom) -> String {
                let qualifier = |qualifier| match qualifier {
                    Qualifier::None => String::new(),
                    Qualifier::Table => format!("{}.", self.table()),
                    Qualifier::Alias => format!("{}.", self.ident("p")),
                    Qualifier::Other => format!("{}.", self.ident("other")),
                };
                let equals = |column, q, v, flipped| {
                    let column = format!("{}{}", qualifier(q), self.ident(column));
                    let value = self.value(v);
                    if flipped {
                        format!("{value} = {column}")
                    } else {
                        format!("{column} = {value}")
                    }
                };
                match atom {
                    Atom::Tenant(q, v, flipped) => equals("tenant_id", q, v, flipped),
                    Atom::Key(q, v, flipped) => equals("id", q, v, flipped),
                    Atom::Loose(at, q, v) => LOOSE[at]
                        .replace("{q}", &qualifier(q))
                        .replace("{v}", self.value(v)),
                }
            }

            fn condition(&self, condition: &Condition) -> String {
                let and_binds_tighter_than_or = |operand: &Condition, in_an_and: bool| match operand
                {
                    Condition::Or(..) if in_an_and => format!("({})", self.condition(operand)),
                    _ => self.condition(operand),
                };
                match condition {
                    Condition::Atom(atom) => self.atom(*atom),
                    Condition::Nested(inner) => format!("({})", self.condition(inner)),
                    Condition::Not(inner) => format!("NOT ({})", self.condition(inner)),
                    Condition::And(left, right) => {
                        format!(
                            "{} AND {}",
                            and_binds_tighter_than_or(left, true),
                            and_binds_tighter_than_or(right, true)
                        )
                    }
                    Condition::Or(left, right) => {
                        format!(
                            "{} OR {}",
                            and_binds_tighter_than_or(left, false),
                            and_binds_tighter_than_or(right, false)
                        )
                    }
                }
            }

            fn sql(&self) -> String {
                let table = self.table();
                let filter = self
                    .condition
                    .as_ref()
                    .map_or_default(|condition| format!(" WHERE {}", self.condition(condition)));
                match &self.kind {
                    Kind::Select { alias: false } => format!("SELECT * FROM {table}{filter}"),
                    Kind::Select { alias: true } => {
                        format!("SELECT * FROM {table} AS {}{filter}", self.ident("p"))
                    }
                    Kind::Update => {
                        let name = self.ident("name");
                        format!("UPDATE {table} SET {name} = 'acme'{filter}")
                    }
                    Kind::Delete => format!("DELETE FROM {table}{filter}"),
                    Kind::Insert(columns) => {
                        let names: Vec<_> = columns.iter().map(|name| self.ident(name)).collect();
                        let values = vec!["1"; columns.len()];
                        format!(
                            "INSERT INTO {table} ({}) VALUES ({})",
                            names.join(", "),
                            values.join(", ")
                        )
                    }
                }
            }
        }

        fn qualifier() -> impl Strategy<Value = Qualifier> {
            prop_oneof![
                3 => Just(Qualifier::None),
                2 => Just(Qualifier::Table),
                1 => Just(Qualifier::Alias),
                1 => Just(Qualifier::Other),
            ]
        }

        fn value() -> impl Strategy<Value = Value> {
            prop_oneof![
                Just(Value::Number),
                Just(Value::Text),
                Just(Value::Placeholder)
            ]
        }

        fn condition() -> impl Strategy<Value = Condition> {
            let atom = prop_oneof![
                2 => (qualifier(), value(), any::<bool>())
                    .prop_map(|(q, v, flipped)| Atom::Tenant(q, v, flipped)),
                1 => (qualifier(), value(), any::<bool>())
                    .prop_map(|(q, v, flipped)| Atom::Key(q, v, flipped)),
                2 => (0..LOOSE.len(), qualifier(), value())
                    .prop_map(|(at, q, v)| Atom::Loose(at, q, v)),
            ];
            atom.prop_map(Condition::Atom)
                .prop_recursive(4, 16, 2, |inner| {
                    let pair = (inner.clone(), inner.clone());
                    prop_oneof![
                        1 => inner.clone().prop_map(|inner| Condition::Nested(Box::new(inner))),
                        1 => inner.clone().prop_map(|inner| Condition::Not(Box::new(inner))),
                        3 => pair.prop_map(|(l, r)| Condition::And(Box::new(l), Box::new(r))),
                        2 => (inner.clone(), inner)
                            .prop_map(|(l, r)| Condition::Or(Box::new(l), Box::new(r))),
                    ]
                })
        }

        fn statement() -> impl Strategy<Value = Statement> {
            let kind = prop_oneof![
                any::<bool>().prop_map(|alias| Kind::Select { alias }),
                Just(Kind::Update),
                Just(Kind::Delete),
                prop::sample::subsequence(vec!["tenant_id", "name", "user_id"], 1..=3)
                    .prop_shuffle()
                    .prop_map(Kind::Insert),
            ];
            (
                prop::sample::select(DRIVERS.to_vec()),
                any::<bool>(),
                prop::bool::weighted(0.8),
                kind,
                prop::option::weighted(0.9, condition()),
            )
                .prop_map(|(driver, quoted, tenant, kind, condition)| Statement {
                    driver,
                    quoted,
                    tenant,
                    kind,
                    condition,
                })
        }

        /// Checks `sql` on each driver. Only text that names the tenant table is stopped.
        fn on_each_driver(sql: &str) -> Result<(), TestCaseError> {
            let guard = Guard::new(vec!["projects".into()]);
            let named = sql.to_ascii_lowercase().contains("projects");
            for driver in DRIVERS {
                let stopped = guard.inspect(driver, sql, None).is_err();
                prop_assert!(named || !stopped, "{:?} stops {}", driver, sql);
            }
            Ok(())
        }

        /// Words of SQL, in any order.
        fn words() -> impl Strategy<Value = String> {
            const WORDS: [&str; 40] = [
                "select",
                "update",
                "delete",
                "insert",
                "into",
                "values",
                "from",
                "where",
                "set",
                "and",
                "or",
                "not",
                "in",
                "exists",
                "join",
                "left",
                "on",
                "using",
                "union",
                "with",
                "as",
                "(",
                ")",
                ",",
                ".",
                ";",
                "*",
                "=",
                "<>",
                "?",
                "$1",
                "1",
                "'a'",
                "null",
                "projects",
                "projects",
                "`projects`",
                "\"projects\"",
                "tenant_id",
                "id",
            ];
            prop::collection::vec(prop::sample::select(WORDS.to_vec()), 0..40)
                .prop_map(|words| words.join(" "))
        }

        proptest! {
            #![proptest_config(ProptestConfig::with_cases(1000))]

            #[test]
            fn the_guard_agrees_with_the_grammar(statement in statement()) {
                let sql = statement.sql();
                let guard = Guard::new(vec!["projects".into()]);
                let inspected = guard.inspect(statement.driver, &sql, None);

                let parsed = !matches!(inspected, Err((Violation::Unchecked, _)));
                prop_assert!(parsed, "the parser refuses {}", sql);
                prop_assert_eq!(inspected.is_ok(), statement.passes(), "{}", sql);
            }

            #[test]
            fn the_guard_checks_any_words_without_a_panic(sql in words()) {
                on_each_driver(&sql)?;
            }

            #[test]
            fn the_guard_checks_any_text_without_a_panic(
                before in any::<String>(),
                after in any::<String>(),
            ) {
                on_each_driver(&format!("{before}{after}"))?;
                on_each_driver(&format!("{before}projects{after}"))?;
            }
        }
    }
}
