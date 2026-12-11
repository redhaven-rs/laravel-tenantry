//! A model of one tenant's life cycle in two processes: its create, work as the tenant, its
//! migrations, and its delete. Stateright checks the properties in each order of their steps.
//!
//! A step is the code of one task between two `.await`s, so a step runs whole. The doc of each
//! step names the functions that it models, and `tests/architecture.rs` checks that they exist.
//! The tenant has an ID that the application chose, because two creates of a new UUID never meet.
//! The model is of production: in the `testing` environment, `database::destroy` drops nothing.

use stateright::{Checker, Model, Property};

const PROCESSES: usize = 2;

/// The servers whose databases a tenant can have.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Driver {
    /// A file for each tenant. The lock of its database is a file beside it.
    Sqlite,
    /// PostgreSQL, MySQL, and MariaDB: a database for each tenant on a server.
    Server,
}

/// What the tenant's database holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
enum Database {
    Absent,
    Empty,
    Migrated,
}

/// The work that a task does.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Op {
    /// `registry::create` with an ID.
    Create,
    /// Work as the tenant, such as a job: `registry::run`.
    Run,
    /// `registry::migrate`, which `tenants:migrate` also runs.
    Migrate,
    /// `registry::delete`.
    Delete,
}

/// The step that a task takes next.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Step {
    /// `database::one_at_a_time`: waits for the lock of the process.
    Lock,
    /// `registry::free`: the ID must have no row. Then `database::register`.
    Free,
    /// `registry::known`: the tenant must have a row. Then `database::register`.
    Known,
    /// `database::in_one_process`: waits for the lock of the database.
    LockDatabase,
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
    /// `registry::down`. Then `database::destroy` forgets the process's connection.
    Down,
    /// `database::destroy`: drops the database. On SQLite, it drops the tables.
    Drop,
    /// `registry::remove`: removes the row.
    Remove,
    Done {
        ok: bool,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct Task {
    process: usize,
    op: Op,
    step: Step,
    /// Whether the read of the migrations found some pending.
    pending: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "each is one fact of the tenant"
)]
struct State {
    /// The tenant's row in the `tenants` table.
    row: bool,
    down: bool,
    database: Database,
    /// The task that holds the lock of the database.
    database_lock: Option<usize>,
    /// For each process, the task that holds its lock.
    process_lock: [Option<usize>; PROCESSES],
    /// For each process, whether it has the tenant's connection.
    registered: [bool; PROCESSES],
    tasks: Vec<Task>,
    /// A migration ran on a database that already had it.
    migrated_twice: bool,
    /// A delete returned, and no create has used the ID since.
    deleted: bool,
}

impl State {
    fn can_step(&self, task: &Task) -> bool {
        match task.step {
            Step::Lock => self.process_lock[task.process].is_none(),
            Step::LockDatabase => self.database_lock.is_none(),
            Step::Done { .. } => false,
            _ => true,
        }
    }

    /// Ends task `index`. It lets go of its locks, and a create that fails forgets its connection.
    fn finish(&mut self, index: usize, ok: bool) {
        let task = &self.tasks[index];
        let process = task.process;
        if !ok && task.op == Op::Create && task.step != Step::Free {
            self.registered[process] = false;
        }
        if self.process_lock[process] == Some(index) {
            self.process_lock[process] = None;
        }
        if self.database_lock == Some(index) {
            self.database_lock = None;
        }
        self.tasks[index].step = Step::Done { ok };
    }

    /// Whether a task of `op` finished without an error.
    fn succeeded(&self, op: Op) -> bool {
        let succeeded = |task: &Task| task.op == op && task.step == Step::Done { ok: true };
        self.tasks.iter().any(succeeded)
    }
}

/// A step of one task.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct Action {
    task: usize,
    process: usize,
    op: Op,
    step: Step,
}

struct Lifecycle {
    driver: Driver,
    /// Whether the tenant exists, migrated, before the tasks start.
    exists: bool,
    /// The process and the work of each task.
    tasks: Vec<(usize, Op)>,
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
}

impl Model for Lifecycle {
    type State = State;
    type Action = Action;

    fn init_states(&self) -> Vec<State> {
        let tasks: Vec<Task> = self
            .tasks
            .iter()
            .map(|&(process, op)| Task {
                process,
                op,
                step: match op {
                    Op::Create => Step::Lock,
                    Op::Run => Step::Start,
                    Op::Migrate | Op::Delete => Step::Known,
                },
                pending: false,
            })
            .collect();
        let database = if self.exists {
            Database::Migrated
        } else {
            Database::Absent
        };
        // Each process can have the connection from earlier work, or not.
        let registered = if self.exists {
            vec![[false, false], [true, false], [false, true], [true, true]]
        } else {
            vec![[false, false]]
        };

        registered
            .into_iter()
            .map(|registered| State {
                row: self.exists,
                down: false,
                database,
                database_lock: None,
                process_lock: [None; PROCESSES],
                registered,
                tasks: tasks.clone(),
                migrated_twice: false,
                deleted: false,
            })
            .collect()
    }

    fn actions(&self, state: &State, actions: &mut Vec<Action>) {
        for (index, task) in state.tasks.iter().enumerate() {
            if state.can_step(task) {
                actions.push(Action {
                    task: index,
                    process: task.process,
                    op: task.op,
                    step: task.step,
                });
            }
        }
    }

    #[expect(clippy::too_many_lines, reason = "one arm for each step")]
    fn next_state(&self, last: &State, action: Action) -> Option<State> {
        let mut state = last.clone();
        let Action {
            task: index,
            process,
            op,
            step,
        } = action;
        let mut next = step;

        match step {
            Step::Lock => {
                state.process_lock[process] = Some(index);
                next = match op {
                    Op::Create => Step::Free,
                    _ => Step::LockDatabase,
                };
            }
            Step::Free if state.row => state.finish(index, false),
            Step::Free => {
                state.registered[process] = true;
                state.deleted = false;
                next = Step::LockDatabase;
            }
            Step::Known if !state.row && op != Op::Run => state.finish(index, false),
            Step::Known => {
                next = match op {
                    Op::Delete => Step::Down,
                    Op::Migrate => Step::Lock,
                    _ => Step::Work,
                };
                if op != Op::Delete {
                    state.registered[process] |= state.row;
                }
            }
            Step::LockDatabase => {
                state.database_lock = Some(index);
                next = match op {
                    Op::Migrate => Step::Recheck,
                    Op::Delete => Step::Drop,
                    _ => self.build(),
                };
            }
            Step::Recheck | Step::Down if !state.row => state.finish(index, false),
            Step::Recheck => next = self.build(),
            Step::CreateDatabase => {
                state.database = state.database.max(Database::Empty);
                next = Step::ReadMigrations;
            }
            Step::ReadMigrations => {
                if state.database == Database::Absent && self.driver == Driver::Server {
                    state.finish(index, false);
                } else {
                    // SQLite makes the file of a database that it opens.
                    state.tasks[index].pending = state.database != Database::Migrated;
                    state.database = state.database.max(Database::Empty);
                    next = Step::RunMigrations;
                }
            }
            Step::RunMigrations => {
                let pending = state.tasks[index].pending;
                if pending && state.database == Database::Migrated {
                    state.migrated_twice = true;
                }
                if pending && state.database != Database::Empty {
                    state.finish(index, false);
                } else {
                    if pending {
                        state.database = Database::Migrated;
                    }
                    state.database_lock = None;
                    match op {
                        Op::Create => next = Step::Write,
                        _ => state.finish(index, true),
                    }
                }
            }
            Step::Write => {
                let ok = !state.row;
                state.row = true;
                state.finish(index, ok);
            }
            Step::Start => {
                next = if state.registered[process] {
                    Step::Work
                } else {
                    Step::Known
                };
            }
            Step::Work => {
                let ok = state.registered[process] && state.database == Database::Migrated;
                state.finish(index, ok);
            }
            Step::Down => {
                state.down = true;
                state.registered[process] = false;
                next = Step::LockDatabase;
            }
            Step::Drop => {
                state.database = state.database.min(self.dropped());
                next = Step::Remove;
            }
            Step::Remove => {
                let ok = state.row;
                state.row = false;
                state.down = false;
                state.deleted |= ok;
                state.finish(index, ok);
            }
            Step::Done { .. } => return None,
        }
        if !matches!(state.tasks[index].step, Step::Done { .. }) {
            state.tasks[index].step = next;
        }

        Some(state)
    }

    fn properties(&self) -> Vec<Property<Self>> {
        let mut properties = vec![
            Property::<Self>::always("a tenant that is up has its tables", |_, state| {
                !state.row || state.down || state.database == Database::Migrated
            }),
            Property::<Self>::always("a migration runs once on a database", |_, state| {
                !state.migrated_twice
            }),
            Property::<Self>::always("a deleted tenant keeps no database", |model, state| {
                !state.deleted || state.database <= model.dropped()
            }),
            Property::<Self>::always("each task can finish", |_, state| {
                let finished = |task: &Task| matches!(task.step, Step::Done { .. });
                let can_step = |task: &Task| state.can_step(task);
                state.tasks.iter().all(finished) || state.tasks.iter().any(can_step)
            }),
        ];
        let has = |op: Op| self.tasks.iter().any(|&(_, task)| task == op);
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

fn check(driver: Driver, exists: bool, tasks: &[(usize, Op)]) {
    let model = Lifecycle {
        driver,
        exists,
        tasks: tasks.to_vec(),
    };

    model.checker().spawn_bfs().join().assert_properties();
}

/// A test on SQLite and a test on a server, of tasks in their processes.
macro_rules! scenario {
    ($name:ident, exists: $exists:expr, $tasks:expr) => {
        mod $name {
            use super::*;

            #[test]
            fn on_sqlite() {
                check(Driver::Sqlite, $exists, &$tasks);
            }

            #[test]
            fn on_a_server() {
                check(Driver::Server, $exists, &$tasks);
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
