//! A model of a tenant's life cycle in two processes: its create, work as the tenant, its
//! migrations, maintenance, and its delete. Stateright checks the properties in each order of
//! their steps, and with a crash of a process at any step.
//!
//! A step is the code of one task between two `.await`s, so a step runs whole. The doc of each
//! step names the functions that it models. `tests/architecture.rs` checks that they exist, and
//! that `AWAITS` has the `.await`s that they have in src/.
//!
//! A `fault!` scenario breaks one property: a fault that the code still has. It fails when the
//! model no longer breaks it.
//! A tenant has an ID that the application chose, because two creates of a new UUID never meet.
//! The model is of production: in the `testing` environment, `database::destroy` drops nothing.
//!
//! Most scenarios have one tenant. A second tenant is there for a listener of `TenantEntered`
//! that migrates it, while its own migrate in the other process waits for the first tenant.
//!
//! A `deploy!` scenario has a process of version 0.1 beside a process of this version, as a
//! rolling deploy has. On PostgreSQL, 0.1 takes its lock inside the tenant's database, and this
//! version takes another one outside it. On MySQL and MariaDB, both versions take the same lock.
//! So a `deploy!` scenario is of PostgreSQL, the server with two locks.

use std::collections::BTreeSet;

use stateright::{Checker, Expectation, Model, Property};

const PROCESSES: usize = 2;

/// The `async fn`s of src/ that the functions of the model call, and that the model has no step
/// of their own for, each with why. `tests/architecture.rs` fails on a call of any other `async fn`
/// of src/ that no doc of the model names. A new lock, for one, is a step of the model.
#[expect(dead_code, reason = "tests/architecture.rs reads it")]
const OUTSIDE_THE_MODEL: &[(&str, &str)] = &[
    (
        "database::copy",
        "Reads the name of the central database in a test alone. The model is of production.",
    ),
    (
        "database::drop_database",
        "The `Drop` step, inside the locks of the database.",
    ),
    (
        "database::found",
        "One read of whether the server has the database, in the step that calls it.",
    ),
    (
        "database::has_each_migration",
        "The `Migrated` step, inside the locks of the database.",
    ),
    (
        "database::lock_file",
        "On SQLite, the lock of the database: the `LockDatabase` step.",
    ),
    (
        "database::statement",
        "One SQL statement, in the step that calls it.",
    ),
    (
        "registry::delete_files",
        "Deletes the tenant's files, which the model doesn't keep.",
    ),
    ("registry::find", "The read of the row: the `Known` step."),
    (
        "tenant::announce",
        "Dispatches an event. `TenantEntered` is the `Enter` step, and the `Listen` step waits for \
         its listener.",
    ),
    (
        "tenant::central",
        "Turns off the guard, then awaits its work alone. `AWAITS` has the work, as \
         `central(free)`.",
    ),
    (
        "tenant::enter",
        "Enters the scope, then awaits its work alone. `AWAITS` has the work, as `enter(async)`.",
    ),
];

/// The calls that each function of the model awaits, in the order of its code. Another task can
/// run at each `.await`, so the steps of the model follow them. `tests/architecture.rs` reads the
/// same list from src/, and fails when the code changes. Then change the model first, and this
/// list after it.
#[expect(dead_code, reason = "tests/architecture.rs reads it")]
const AWAITS: &[(&str, &[&str])] = &[
    (
        "database::create",
        &["async", "statement", "found", "statement", "found", "close"],
    ),
    (
        "database::destroy",
        &[
            "first",
            "then",
            "register",
            "first",
            "drop_database",
            "then",
            "in_one_process(with_the_lock_of_0_1)",
        ],
    ),
    (
        "database::in_one_process",
        &[
            "lock_file",
            "scope",
            "async",
            "begin",
            "statement",
            "scalar",
            "scope",
            "close",
        ],
    ),
    ("database::one_at_a_time", &["work", "lock", "scope"]),
    (
        "database::prepare",
        &[
            "register",
            "check",
            "create",
            "with_the_lock_of_0_1",
            "one_at_a_time(within(in_one_process))",
            "close",
        ],
    ),
    ("database::register", &["copy"]),
    (
        "database::with_the_lock_of_0_1",
        &[
            "work",
            "found",
            "close",
            "work",
            "async",
            "begin",
            "statement",
            "work",
            "close",
        ],
    ),
    (
        "database::when_migrated",
        &[
            "then",
            "register",
            "has_each_migration",
            "then",
            "in_one_process(with_the_lock_of_0_1)",
        ],
    ),
    (
        "registry::Create::run",
        &["one_at_a_time(build)", "write", "dispatch"],
    ),
    (
        "registry::build",
        &["central(free)", "scope", "write", "destroy"],
    ),
    ("registry::create", &[]),
    (
        "registry::delete",
        &[
            "known",
            "delete_files",
            "central(remove)",
            "destroy(set_down)",
            "dispatch",
        ],
    ),
    ("registry::down", &["known", "set_down"]),
    ("registry::free", &["exists", "value"]),
    ("registry::known", &["find"]),
    ("registry::migrate", &["known", "prepare"]),
    ("registry::prepare", &["known", "prepare"]),
    ("registry::remove", &["transaction(Ok)", "delete", "delete"]),
    ("registry::run", &["run_as"]),
    (
        "registry::run_as",
        &["known", "register", "async", "within"],
    ),
    ("registry::set_down", &["central(update)"]),
    ("registry::up", &["known", "when_migrated(set_down)"]),
    (
        "registry::write",
        &[
            "central(transaction(Ok))",
            "insert",
            "insert",
            "central(free)",
        ],
    ),
    (
        "tenant::within",
        &["enter", "enter(async)", "announce", "work", "announce"],
    ),
];

/// The servers whose databases a tenant can have.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Driver {
    /// A file for each tenant. The lock of its database is a file beside it.
    Sqlite,
    /// PostgreSQL, MySQL, and MariaDB: a database for each tenant on a server.
    Server,
}

/// What a tenant's database holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
enum Database {
    Absent,
    Empty,
    Migrated,
}

/// The work that a task does.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Op {
    /// `registry::create` with an ID: `registry::Create::run`, then `registry::build`.
    Create,
    /// Work as the tenant, such as a job: `registry::run`.
    Run,
    /// `registry::migrate`, which `tenants:migrate` also runs.
    Migrate,
    /// `registry::delete`.
    Delete,
    /// `registry::down`, which `tenants:down` also runs.
    Down,
    /// `registry::up`, which `tenants:up` also runs.
    Up,
    /// A create of version 0.1. It checks that the ID has no row, creates the database, takes the
    /// lock of 0.1 in it, and migrates. It writes the row last. It has no lock outside the database.
    OldCreate,
    /// A migrate of version 0.1. It checks that the tenant has a row, then migrates as `OldCreate`
    /// does.
    OldMigrate,
}

/// The step that a task takes next.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Step {
    /// A listener's migrate, before its event.
    Idle,
    /// `database::one_at_a_time`: waits for the lock of the process. A listener's migrate has it
    /// from the task that dispatched the event.
    Lock,
    /// `registry::free`: the ID must have no row. Then `database::register`.
    Free,
    /// `registry::known`: the tenant must have a row. Then `database::register`. A delete's
    /// `database::destroy` then forgets the process's connection.
    Known,
    /// `tenant::within` in `database::prepare`: dispatches `TenantEntered`, whose listener starts
    /// its migrate.
    Enter,
    /// `tenant::within`: waits for the listener to end. A listener that fails is reported.
    Listen,
    /// `database::in_one_process`: waits for the lock of the database.
    LockDatabase,
    /// `database::with_the_lock_of_0_1`: when the database exists, waits for the lock that version
    /// 0.1 takes in it. A task of 0.1 takes the same lock, and fails when the database is gone.
    LockOf01,
    /// `registry::prepare`: inside the lock, the tenant must still have a row.
    Recheck,
    /// `database::create`: creates the database when the server doesn't have it.
    CreateDatabase,
    /// `Migrator::ran`: reads which migrations ran.
    ReadMigrations,
    /// `Migrator::run`: runs the migrations that were pending at the read.
    RunMigrations,
    /// `registry::write`: writes the row, which the key refuses for an ID in use.
    Write,
    /// `registry::run_as`: checks whether the process has the tenant's connection.
    Start,
    /// The work: a query on the tenant's tables.
    Work,
    /// `registry::set_down` in `database::destroy`, inside the lock of the database: a delete
    /// takes the tenant down. A row that another delete removed takes no write.
    Down,
    /// `database::destroy`: drops the database. On SQLite, it drops the tables.
    Drop,
    /// `registry::remove`: removes the row.
    Remove,
    /// `database::when_migrated`: inside the lock, an up reads the migrations that ran. A
    /// database without each of them refuses the up.
    Migrated,
    /// `registry::set_down`: writes `down` to the row, after `registry::known` for a down, and
    /// inside the lock for an up. A row that a delete removed takes no write.
    SetDown,
    Done {
        ok: bool,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct Task {
    process: usize,
    op: Op,
    tenant: usize,
    step: Step,
    /// Whether the read of the migrations found some pending.
    pending: bool,
    /// The task of the listener's migrate, which `Enter` starts.
    listener: Option<usize>,
    /// The task whose event started this listener's migrate.
    caller: Option<usize>,
}

/// What the model keeps of one tenant.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "each is one fact of the tenant"
)]
struct Tenant {
    /// The tenant's row in the `tenants` table.
    row: bool,
    down: bool,
    database: Database,
    /// The task that holds the lock of the database.
    database_lock: Option<usize>,
    /// The task that holds the lock that version 0.1 takes inside the database.
    lock_of_0_1: Option<usize>,
    /// For each process, whether it has the tenant's connection.
    registered: [bool; PROCESSES],
    /// A migration ran on a database that already had it.
    migrated_twice: bool,
    /// A delete returned, and no create has used the ID since.
    deleted: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct State {
    tenants: Vec<Tenant>,
    /// For each process, the task that holds its lock.
    process_lock: [Option<usize>; PROCESSES],
    tasks: Vec<Task>,
    /// A process crashed. The model has one crash at most, which keeps it small.
    crashed: bool,
}

impl State {
    fn can_step(&self, task: &Task) -> bool {
        match task.step {
            Step::Lock => {
                let holder = self.process_lock[task.process];
                holder.is_none() || holder == task.caller
            }
            Step::LockDatabase => self.tenants[task.tenant].database_lock.is_none(),
            Step::LockOf01 => {
                let tenant = &self.tenants[task.tenant];
                tenant.database == Database::Absent || tenant.lock_of_0_1.is_none()
            }
            Step::Listen => task
                .listener
                .is_some_and(|listener| self.tasks[listener].is_finished()),
            Step::Idle | Step::Done { .. } => false,
            _ => true,
        }
    }

    /// Ends task `index`. It lets go of its locks, and a create that fails forgets its connection.
    fn finish(&mut self, index: usize, ok: bool) {
        let task = &self.tasks[index];
        let (process, tenant) = (task.process, task.tenant);
        if !ok && task.op == Op::Create && task.step != Step::Free {
            self.tenants[tenant].registered[process] = false;
        }
        if self.process_lock[process] == Some(index) {
            self.process_lock[process] = None;
        }
        if self.tenants[tenant].database_lock == Some(index) {
            self.tenants[tenant].database_lock = None;
        }
        if self.tenants[tenant].lock_of_0_1 == Some(index) {
            self.tenants[tenant].lock_of_0_1 = None;
        }
        self.tasks[index].step = Step::Done { ok };
    }

    /// Process `process` stops. Its tasks end without their next steps. The server ends its
    /// sessions, so its locks go, and the process that starts again has no connection.
    fn crash(&mut self, process: usize) {
        for (index, task) in self.tasks.iter_mut().enumerate() {
            if task.process != process {
                continue;
            }
            if !task.is_finished() {
                task.step = Step::Done { ok: false };
            }
            for tenant in &mut self.tenants {
                if tenant.database_lock == Some(index) {
                    tenant.database_lock = None;
                }
                if tenant.lock_of_0_1 == Some(index) {
                    tenant.lock_of_0_1 = None;
                }
            }
        }
        for tenant in &mut self.tenants {
            tenant.registered[process] = false;
        }
        self.process_lock[process] = None;
        self.crashed = true;
    }

    /// Whether a task of `op` finished without an error.
    fn succeeded(&self, op: Op) -> bool {
        let succeeded = |task: &Task| task.op == op && task.step == Step::Done { ok: true };
        self.tasks.iter().any(succeeded)
    }
}

impl Task {
    /// Whether the task ended, or is a listener's migrate whose event never came.
    fn is_finished(&self) -> bool {
        matches!(self.step, Step::Idle | Step::Done { .. })
    }

    /// The step after the checks of a create or a migrate.
    fn entered(&self) -> Step {
        match self.listener {
            Some(_) => Step::Enter,
            None => Step::LockDatabase,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum Action {
    /// A step of one task.
    Step {
        task: usize,
        process: usize,
        op: Op,
        step: Step,
    },
    /// A process stops, such as when its server restarts, between two steps of its tasks.
    Crash { process: usize },
}

/// A task to start: its process, its work, its tenant, and the tenant that a listener of its
/// `TenantEntered` migrates.
#[derive(Clone, Copy)]
struct Work {
    process: usize,
    op: Op,
    tenant: usize,
    listener_migrates: Option<usize>,
}

impl From<(usize, Op)> for Work {
    fn from((process, op): (usize, Op)) -> Self {
        Self {
            process,
            op,
            tenant: 0,
            listener_migrates: None,
        }
    }
}

struct Lifecycle {
    driver: Driver,
    /// Whether each tenant exists, migrated, before the tasks start.
    exists: bool,
    tasks: Vec<Work>,
}

impl Lifecycle {
    /// What `database::destroy` leaves.
    fn dropped(&self) -> Database {
        match self.driver {
            Driver::Sqlite => Database::Empty,
            Driver::Server => Database::Absent,
        }
    }

    /// The step that builds the database, inside its lock.
    fn build(&self) -> Step {
        match self.driver {
            Driver::Sqlite => Step::ReadMigrations,
            Driver::Server => Step::CreateDatabase,
        }
    }

    /// The step before `then`, inside the lock of the database. SQLite has no lock of 0.1.
    fn locked(&self, then: Step) -> Step {
        match self.driver {
            Driver::Sqlite => then,
            Driver::Server => Step::LockOf01,
        }
    }

    fn tenants(&self) -> usize {
        let tenants = self.tasks.iter().flat_map(|work| {
            let migrated = work.listener_migrates;
            std::iter::once(work.tenant).chain(migrated)
        });
        tenants.max().map_or(1, |last| last + 1)
    }
}

impl Model for Lifecycle {
    type State = State;
    type Action = Action;

    fn init_states(&self) -> Vec<State> {
        let mut tasks = Vec::new();
        for work in &self.tasks {
            let start = |op, tenant, step| Task {
                process: work.process,
                op,
                tenant,
                step,
                pending: false,
                listener: None,
                caller: None,
            };
            let index = tasks.len();
            tasks.push(start(
                work.op,
                work.tenant,
                match work.op {
                    Op::Create => Step::Lock,
                    Op::OldCreate => Step::Free,
                    Op::Run => Step::Start,
                    Op::Migrate | Op::OldMigrate | Op::Delete | Op::Down | Op::Up => Step::Known,
                },
            ));
            if let Some(tenant) = work.listener_migrates {
                tasks[index].listener = Some(index + 1);
                tasks.push(Task {
                    caller: Some(index),
                    ..start(Op::Migrate, tenant, Step::Idle)
                });
            }
        }
        let database = if self.exists {
            Database::Migrated
        } else {
            Database::Absent
        };
        // Each process can have each tenant's connection from earlier work, or not.
        let tenants = self.tenants();
        let assignments = if self.exists {
            1 << (PROCESSES * tenants)
        } else {
            1
        };

        (0..assignments)
            .map(|bits: usize| State {
                tenants: (0..tenants)
                    .map(|tenant| Tenant {
                        row: self.exists,
                        down: false,
                        database,
                        database_lock: None,
                        lock_of_0_1: None,
                        registered: std::array::from_fn(|process| {
                            bits >> (tenant * PROCESSES + process) & 1 == 1
                        }),
                        migrated_twice: false,
                        deleted: false,
                    })
                    .collect(),
                process_lock: [None; PROCESSES],
                tasks: tasks.clone(),
                crashed: false,
            })
            .collect()
    }

    fn actions(&self, state: &State, actions: &mut Vec<Action>) {
        for (index, task) in state.tasks.iter().enumerate() {
            if state.can_step(task) {
                actions.push(Action::Step {
                    task: index,
                    process: task.process,
                    op: task.op,
                    step: task.step,
                });
            }
        }
        if !state.crashed {
            for process in 0..PROCESSES {
                let works = |task: &Task| task.process == process && !task.is_finished();
                if state.tasks.iter().any(works) {
                    actions.push(Action::Crash { process });
                }
            }
        }
    }

    #[expect(clippy::too_many_lines, reason = "one arm for each step")]
    fn next_state(&self, last: &State, action: Action) -> Option<State> {
        let mut state = last.clone();
        let (index, process, op, step) = match action {
            Action::Step {
                task,
                process,
                op,
                step,
            } => (task, process, op, step),
            Action::Crash { process } => {
                state.crash(process);
                return Some(state);
            }
        };
        let task = state.tasks[index].clone();
        let tenant = &mut state.tenants[task.tenant];
        let mut next = step;

        match step {
            Step::Lock => {
                state.process_lock[process].get_or_insert(index);
                next = match op {
                    Op::Create => Step::Free,
                    _ => task.entered(),
                };
            }
            Step::Free if tenant.row => state.finish(index, false),
            Step::Free => {
                tenant.registered[process] = true;
                tenant.deleted = false;
                next = match op {
                    Op::OldCreate => Step::CreateDatabase,
                    _ => task.entered(),
                };
            }
            Step::Known if !tenant.row && op != Op::Run => state.finish(index, false),
            Step::Known => {
                next = match op {
                    Op::Delete | Op::Up => Step::LockDatabase,
                    Op::Migrate => Step::Lock,
                    Op::OldMigrate => Step::CreateDatabase,
                    Op::Down => Step::SetDown,
                    _ => Step::Work,
                };
                if matches!(op, Op::Migrate | Op::OldMigrate | Op::Run | Op::Create) {
                    tenant.registered[process] |= tenant.row;
                }
                if op == Op::Delete {
                    tenant.registered[process] = false;
                }
            }
            Step::Enter => {
                if let Some(listener) = task.listener {
                    state.tasks[listener].step = Step::Known;
                }
                next = Step::Listen;
            }
            Step::Listen => next = Step::LockDatabase,
            Step::LockDatabase => {
                tenant.database_lock = Some(index);
                next = match op {
                    Op::Migrate => Step::Recheck,
                    Op::Delete => self.locked(Step::Down),
                    Op::Up => self.locked(Step::Migrated),
                    _ => self.build(),
                };
            }
            Step::LockOf01 if tenant.database == Database::Absent => match op {
                Op::OldCreate | Op::OldMigrate => state.finish(index, false),
                Op::Delete => next = Step::Down,
                Op::Up => next = Step::Migrated,
                _ => next = Step::ReadMigrations,
            },
            Step::LockOf01 => {
                tenant.lock_of_0_1 = Some(index);
                next = match op {
                    Op::Delete => Step::Down,
                    Op::Up => Step::Migrated,
                    _ => Step::ReadMigrations,
                };
            }
            Step::Recheck if !tenant.row => state.finish(index, false),
            Step::Recheck => next = self.build(),
            Step::CreateDatabase => {
                tenant.database = tenant.database.max(Database::Empty);
                next = Step::LockOf01;
            }
            Step::ReadMigrations => {
                if tenant.database == Database::Absent && self.driver == Driver::Server {
                    state.finish(index, false);
                } else {
                    // SQLite makes the file of a database that it opens.
                    let pending = tenant.database != Database::Migrated;
                    tenant.database = tenant.database.max(Database::Empty);
                    state.tasks[index].pending = pending;
                    next = Step::RunMigrations;
                }
            }
            Step::RunMigrations => {
                let pending = task.pending;
                if pending && tenant.database == Database::Migrated {
                    tenant.migrated_twice = true;
                }
                if pending && tenant.database != Database::Empty {
                    state.finish(index, false);
                } else {
                    if pending {
                        tenant.database = Database::Migrated;
                    }
                    tenant.database_lock = None;
                    tenant.lock_of_0_1 = None;
                    match op {
                        Op::Create | Op::OldCreate => next = Step::Write,
                        _ => state.finish(index, true),
                    }
                }
            }
            Step::Write => {
                let ok = !tenant.row;
                tenant.row = true;
                state.finish(index, ok);
            }
            Step::Start => {
                next = if tenant.registered[process] {
                    Step::Work
                } else {
                    Step::Known
                };
            }
            Step::Work => {
                let ok = tenant.registered[process] && tenant.database == Database::Migrated;
                state.finish(index, ok);
            }
            Step::Down => {
                tenant.down |= tenant.row;
                next = Step::Drop;
            }
            Step::Drop => {
                tenant.database = tenant.database.min(self.dropped());
                next = Step::Remove;
            }
            Step::Remove => {
                let ok = tenant.row;
                tenant.row = false;
                tenant.down = false;
                tenant.deleted |= ok;
                state.finish(index, ok);
            }
            Step::Migrated if tenant.database != Database::Migrated => state.finish(index, false),
            Step::Migrated => next = Step::SetDown,
            Step::SetDown => {
                if tenant.row {
                    tenant.down = op == Op::Down;
                }
                state.finish(index, true);
            }
            Step::Idle | Step::Done { .. } => return None,
        }
        if !matches!(state.tasks[index].step, Step::Done { .. }) {
            state.tasks[index].step = next;
        }

        Some(state)
    }

    fn properties(&self) -> Vec<Property<Self>> {
        let mut properties = vec![
            Property::<Self>::always("a tenant that is up has its tables", |_, state| {
                let up_without_tables = |tenant: &Tenant| {
                    tenant.row && !tenant.down && tenant.database != Database::Migrated
                };
                !state.tenants.iter().any(up_without_tables)
            }),
            Property::<Self>::always("a migration runs once on a database", |_, state| {
                !state.tenants.iter().any(|tenant| tenant.migrated_twice)
            }),
            Property::<Self>::always("a deleted tenant keeps no database", |model, state| {
                let kept = |tenant: &Tenant| tenant.deleted && tenant.database > model.dropped();
                !state.tenants.iter().any(kept)
            }),
            Property::<Self>::always("each task can finish", |_, state| {
                let can_step = |task: &Task| state.can_step(task);
                state.tasks.iter().all(Task::is_finished) || state.tasks.iter().any(can_step)
            }),
        ];
        let has = |op: Op| self.tasks.iter().any(|work| work.op == op);
        if has(Op::Create) {
            properties.push(Property::<Self>::sometimes(
                "a create succeeds",
                |_, state| state.succeeded(Op::Create),
            ));
        }
        if has(Op::Run) {
            properties.push(Property::<Self>::sometimes(
                "work runs on the tables",
                |_, state| state.succeeded(Op::Run),
            ));
        }
        if has(Op::Migrate) {
            properties.push(Property::<Self>::sometimes(
                "a migrate succeeds",
                |_, state| state.succeeded(Op::Migrate),
            ));
        }
        if has(Op::Delete) {
            properties.push(Property::<Self>::sometimes(
                "a delete succeeds",
                |_, state| state.succeeded(Op::Delete),
            ));
        }

        properties
    }
}

fn check(driver: Driver, exists: bool, tasks: &[Work]) {
    let model = Lifecycle {
        driver,
        exists,
        tasks: tasks.to_vec(),
    };

    model.checker().spawn_bfs().join().assert_properties();
}

/// Checks that the model breaks the property `fault`, and keeps each other one. A fault of the
/// code that a later change fixes.
fn check_fault(driver: Driver, exists: bool, tasks: &[Work], fault: &str) {
    let model = Lifecycle {
        driver,
        exists,
        tasks: tasks.to_vec(),
    };
    let expected: BTreeSet<&str> = model
        .properties()
        .iter()
        .filter(|property| property.expectation != Expectation::Always || property.name == fault)
        .map(|property| property.name)
        .collect();

    let checker = model.checker().spawn_bfs().join();
    let found: BTreeSet<&str> = checker.discoveries().keys().copied().collect();
    assert_eq!(
        found, expected,
        "\nThe model no longer breaks only \"{fault}\". If the code doesn't have the fault now, \
         move this scenario from `fault!` to `scenario!`.\n"
    );
}

/// A migrate of `tenant` in `process`, whose listener of `TenantEntered` migrates `other`.
fn migrate_with_a_listener(process: usize, tenant: usize, other: usize) -> Work {
    Work {
        process,
        op: Op::Migrate,
        tenant,
        listener_migrates: Some(other),
    }
}

/// A test on SQLite and a test on a server, of tasks in their processes.
macro_rules! scenario {
    ($name:ident, exists: $exists:expr, $tasks:expr) => {
        mod $name {
            use super::*;

            #[test]
            fn on_sqlite() {
                check(Driver::Sqlite, $exists, &$tasks.map(Work::from));
            }

            #[test]
            fn on_a_server() {
                check(Driver::Server, $exists, &$tasks.map(Work::from));
            }
        }
    };
}

/// A scenario whose tasks break the property `$fault`: a fault that the code still has.
#[expect(
    unused_macros,
    reason = "the model knows no fault now; a fault that it finds goes in a `fault!` scenario"
)]
macro_rules! fault {
    ($name:ident, exists: $exists:expr, $tasks:expr, $fault:literal) => {
        mod $name {
            use super::*;

            #[test]
            fn on_sqlite() {
                check_fault(Driver::Sqlite, $exists, &$tasks.map(Work::from), $fault);
            }

            #[test]
            fn on_a_server() {
                check_fault(Driver::Server, $exists, &$tasks.map(Work::from), $fault);
            }
        }
    };
}

scenario!(two_creates_of_one_id, exists: false, [(0, Op::Create), (1, Op::Create)]);
scenario!(a_delete_while_work_runs_as_the_tenant, exists: true, [(0, Op::Delete), (1, Op::Run)]);
scenario!(a_delete_while_the_tenant_migrates, exists: true, [(0, Op::Delete), (1, Op::Migrate)]);
scenario!(a_delete_and_a_create_of_the_same_id, exists: true, [(0, Op::Delete), (1, Op::Create)]);
scenario!(two_deletes_and_a_migrate, exists: true, [(0, Op::Delete), (1, Op::Delete), (0, Op::Migrate)]);
scenario!(
    each_op_at_once,
    exists: true,
    [(0, Op::Delete), (0, Op::Run), (1, Op::Create), (1, Op::Migrate)]
);
scenario!(
    each_op_in_one_process,
    exists: true,
    [(0, Op::Delete), (0, Op::Create), (0, Op::Migrate), (0, Op::Run)]
);
scenario!(
    two_tenants_whose_listeners_migrate_each_other,
    exists: true,
    [migrate_with_a_listener(0, 0, 1), migrate_with_a_listener(1, 1, 0)]
);
scenario!(a_down_and_an_up_while_the_tenant_migrates, exists: true, [(0, Op::Down), (1, Op::Migrate), (0, Op::Up)]);
scenario!(an_up_while_the_tenant_is_created, exists: false, [(0, Op::Create), (1, Op::Up)]);
scenario!(an_up_while_the_tenant_is_deleted, exists: true, [(0, Op::Delete), (1, Op::Up)]);

/// A scenario of a rolling deploy, on PostgreSQL. The tasks of version 0.1 are `OldCreate` and
/// `OldMigrate`, in a process of their own. A scenario with `$fault` breaks that property: a fault
/// of 0.1 that this version can't fix.
macro_rules! deploy {
    ($name:ident, exists: $exists:expr, $tasks:expr) => {
        #[test]
        fn $name() {
            check(Driver::Server, $exists, &$tasks.map(Work::from));
        }
    };
    ($name:ident, exists: $exists:expr, $tasks:expr, $fault:literal) => {
        #[test]
        fn $name() {
            check_fault(Driver::Server, $exists, &$tasks.map(Work::from), $fault);
        }
    };
}

deploy!(a_create_and_a_create_of_0_1_of_one_id, exists: false, [(0, Op::Create), (1, Op::OldCreate)]);
deploy!(
    a_migrate_of_0_1_while_the_tenant_migrates_and_goes_up,
    exists: true,
    [(0, Op::Migrate), (0, Op::Up), (1, Op::OldMigrate)]
);
deploy!(
    a_create_of_0_1_while_the_tenant_is_deleted_and_created,
    exists: true,
    [(0, Op::Delete), (0, Op::Create), (1, Op::OldCreate)]
);
deploy!(
    a_migrate_of_0_1_after_a_delete_builds_the_database_again,
    exists: true,
    [(0, Op::Delete), (1, Op::OldMigrate)],
    "a deleted tenant keeps no database"
);
