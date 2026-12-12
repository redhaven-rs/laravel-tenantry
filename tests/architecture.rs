//! Rules for the shape of `src/`, read from its syntax. Each failure says how to fix it.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;

use proc_macro2::{LineColumn, TokenStream, TokenTree};
use syn::spanned::Spanned;
use syn::visit::{self, Visit};
use syn::{Item, UseTree};

/// The modules of `src/`, from the bottom layer up. A module uses only the modules below it.
const LAYERS: [&str; 10] = [
    "tenant",
    "model",
    "binding",
    "host",
    "guard",
    "database",
    "registry",
    "identify",
    "impersonation",
    "commands",
];

/// The framework's surfaces, and the only modules that use each one.
const SURFACES: [(&str, &[&str], &str); 10] = [
    (
        "sqlparser",
        &[],
        "Only the crate `laravel-tenantry-guard` parses SQL. Ask its `Guard` instead of parsing \
         the SQL again.",
    ),
    (
        "laravel_tenantry_guard",
        &["guard"],
        "`src/guard.rs` is the one way in to the guard crate. Add what you need there.",
    ),
    (
        "laravel_tenantry_host",
        &["host"],
        "`src/host.rs` is the one way in to the host crate. Use `crate::host`.",
    ),
    (
        "laravel_tenantry_macros",
        &["model"],
        "`src/model.rs` is the one way in to the macros crate. Re-export what you need there.",
    ),
    (
        "laravel_tenantry_database_url",
        &["database"],
        "Only `src/database.rs` builds the URLs of databases. Add what you need there.",
    ),
    (
        "laravel_database",
        &["commands", "database"],
        "`laravel_database` is the framework's own crate, outside its public API. Put the call \
         in `src/database.rs`, and use it from there.",
    ),
    (
        "laravel::console",
        &["commands"],
        "Console commands live in `src/commands.rs`.",
    ),
    (
        "laravel::http",
        &["identify", "impersonation"],
        "Requests are read in `src/identify.rs`. Give the code what it needs from the request, \
         such as the tenant's ID, not the request.",
    ),
    (
        "laravel::routing",
        &["binding"],
        "Route model binding lives in `src/binding.rs`. Find a tenant model for a route there, \
         through `TenantModel::ours`.",
    ),
    (
        "laravel::axum",
        &["binding"],
        "Only `src/binding.rs` implements an extractor. Read the rest of a request through \
         `laravel::http` in `src/identify.rs`.",
    ),
];

/// The modules that may turn off the tenant guard with `central`.
const CENTRAL: [&str; 4] = ["identify", "impersonation", "registry", "tenant"];

#[test]
fn each_module_uses_only_the_modules_below_it() {
    let source = Source::read();
    let mut broken = Vec::new();
    for module in source.modules.keys().filter(|module| *module != "lib") {
        if !LAYERS.contains(&module.as_str()) {
            broken.push(format!(
                "src/{module}.rs has no layer. Add `{module}` to `LAYERS` in \
                 tests/architecture.rs, above every module that it uses."
            ));
        }
    }
    for ((from, to), line) in source.uses() {
        if layer(&to) > layer(&from) {
            let below = LAYERS.get(..layer(&from)).unwrap_or_default();
            let fix = if below.is_empty() {
                format!(
                    "`{from}` is the bottom layer. Move what it needs from `{to}` into `{from}`."
                )
            } else {
                format!(
                    "`{from}` uses only the modules below it: `{}`. Move what it needs from \
                     `{to}` down into one of them, or into `{from}`.",
                    below.join("`, `")
                )
            };
            broken.push(format!(
                "src/{from}.rs:{line} uses `{to}`, which is above it. {fix}"
            ));
        }
    }

    assert!(broken.is_empty(), "\n{}\n", broken.join("\n"));
}

#[test]
fn only_its_owners_use_each_framework_surface() {
    let source = Source::read();
    let mut broken = Vec::new();
    for (module, paths) in &source.modules {
        for (path, line) in paths {
            let path = path.join("::");
            for (surface, owners, why) in SURFACES {
                let on_surface = path == surface || path.starts_with(&format!("{surface}::"));
                if on_surface && !owners.contains(&module.as_str()) {
                    broken.push(format!("src/{module}.rs:{line} uses `{surface}`. {why}"));
                }
            }
        }
    }
    broken.dedup();

    assert!(broken.is_empty(), "\n{}\n", broken.join("\n"));
}

#[test]
fn only_registry_identify_and_impersonation_turn_off_the_guard() {
    let source = Source::read();
    let mut broken = Vec::new();
    for (module, paths) in &source.modules {
        if CENTRAL.contains(&module.as_str()) {
            continue;
        }
        for (path, line) in paths {
            let path: Vec<&str> = path.iter().map(String::as_str).collect();
            let central = match path.as_slice() {
                ["crate" | "tenant", "central"] | ["crate", "tenant", "central"] => true,
                ["central"] => module == "lib",
                _ => false,
            };
            if central {
                broken.push(format!(
                    "src/{module}.rs:{line} uses `central`, which turns off the tenant guard for \
                     the work inside it. Only `{}` may. Run tenant work in `run`. Work on the \
                     `tenants` and `domains` tables belongs in `src/registry.rs`.",
                    CENTRAL.join("`, `"),
                ));
            }
        }
    }

    assert!(broken.is_empty(), "\n{}\n", broken.join("\n"));
}

#[test]
fn the_library_has_no_comments() {
    let found = comments();

    assert!(
        found.is_empty(),
        "\nThe library crates have `//` comments:\n{}\nPut the fact of each comment in a name, a \
         type, an assert's message, or a test that fails without it. Then delete the comment.\n",
        found.join("\n"),
    );
}

#[test]
fn private_items_have_no_docs() {
    let mut found = Vec::new();
    for (file, text) in library_files() {
        let mut docs = PrivateDocs::default();
        docs.visit_file(&syn::parse_file(&text).expect("a file of the library parses"));
        found.extend(docs.0.into_iter().map(|line| format!("{file}:{line}")));
    }

    assert!(
        found.is_empty(),
        "\nItems that aren't `pub` have doc lines:\n{}\nRustdoc shows no private item, so its doc \
         is a comment. Put the fact of each line in a name, a type, an assert's message, or a test \
         that fails without it. Then delete the line. Text that a derive reads, such as clap's \
         help, goes in its attribute: `#[arg(help = \"...\")]`.\n",
        found.join("\n"),
    );
}

#[test]
fn the_lifecycle_model_names_functions_that_src_has() {
    let functions = functions();
    let missing: Vec<_> = Model::read()
        .named
        .into_iter()
        .filter(|name| !functions.contains_key(name))
        .collect();

    assert!(
        missing.is_empty(),
        "\ntests/lifecycle.rs models {}, which src/ no longer has. Change the steps of the model \
         to match the code, then name the functions that they model now.\n",
        missing.join(", "),
    );
}

#[test]
fn the_lifecycle_model_has_the_awaits_of_src() {
    let functions = functions();
    let model = Model::read();
    let mut broken = Vec::new();
    for name in &model.named {
        let Some(Function { awaits: code, .. }) = functions.get(name) else {
            continue;
        };
        match model.awaits.get(name) {
            None => broken.push(format!(
                "tests/lifecycle.rs models `{name}`, and `AWAITS` doesn't have it. Check that the \
                 steps of the model match its `.await`s, then add it: (\"{name}\", &{code:?})."
            )),
            Some(modeled) if modeled != code => broken.push(format!(
                "`{name}` awaits {code:?} in src/. The model in tests/lifecycle.rs is of {modeled:?}. \
                 Another task can run at each `.await`, so the model has a step for each. Change \
                 the steps of the model to match the code, then set its entry in `AWAITS`."
            )),
            Some(_) => {}
        }
    }
    for name in model
        .awaits
        .keys()
        .filter(|name| !model.named.contains(*name))
    {
        broken.push(format!(
            "`AWAITS` in tests/lifecycle.rs has `{name}`, and no doc of the model names it. Name \
             it in the doc of the step that models it, or remove it from `AWAITS`."
        ));
    }

    assert!(broken.is_empty(), "\n{}\n", broken.join("\n"));
}

#[test]
fn each_async_call_of_the_lifecycle_model_is_in_it_or_outside_it() {
    let functions = functions();
    let model = Model::read();
    let mut broken = Vec::new();
    let mut called = BTreeSet::new();
    for name in &model.named {
        let Some(function) = functions.get(name) else {
            continue;
        };
        for call in &function.calls {
            called.insert(call);
            if !model.named.contains(call) && !model.outside.contains_key(call) {
                broken.push(format!(
                    "`{name}` calls `{call}`, an `async fn` of src/, and tests/lifecycle.rs \
                     neither models it nor has it in `OUTSIDE_THE_MODEL`. Another task can run at \
                     each `.await` inside it, such as one that waits for a lock. If that task can \
                     change what the model checks, model it: name `{call}` in the doc of the step \
                     that models it, and add its `.await`s to `AWAITS`. Else add it to \
                     `OUTSIDE_THE_MODEL`, with why."
                ));
            }
        }
    }
    for name in model.outside.keys() {
        if model.named.contains(name) {
            broken.push(format!(
                "`OUTSIDE_THE_MODEL` in tests/lifecycle.rs has `{name}`, and a doc of the model \
                 names it. A function is in the model or outside it. Remove it from \
                 `OUTSIDE_THE_MODEL`, or its name from the doc."
            ));
        } else if !called.contains(name) {
            broken.push(format!(
                "`OUTSIDE_THE_MODEL` in tests/lifecycle.rs has `{name}`, and no function of the \
                 model calls it. Remove it from `OUTSIDE_THE_MODEL`."
            ));
        }
    }

    assert!(broken.is_empty(), "\n{}\n", broken.join("\n"));
}

#[test]
fn no_name_of_a_deployment_starts_another() {
    let tests = concat!(env!("CARGO_MANIFEST_DIR"), "/tests");
    let mut names = Vec::new();
    let mut broken = Vec::new();
    for entry in fs::read_dir(tests).expect("tests/ is readable") {
        let path = entry.expect("tests/ is readable").path();
        if path.extension().is_none_or(|extension| extension != "rs") {
            continue;
        }
        let file = format!(
            "tests/{}",
            path.file_name().expect("a file").to_string_lossy()
        );
        let text = fs::read_to_string(&path).expect("a test file is readable");
        let mut found = Deployments::default();
        found.visit_file(&syn::parse_file(&text).expect("a test file parses"));
        for (name, line) in found.0 {
            match name {
                Some(name) => names.push((name, format!("{file}:{line}"))),
                None => broken.push(format!(
                    "{file}:{line} names a `Deployment` with no string literal. Give \
                     `Deployment::new` the name itself, such as `Deployment::new(\"held\")`, so \
                     that tests/architecture.rs can read it."
                )),
            }
        }
    }
    assert!(
        !names.is_empty(),
        "No test file calls `Deployment::new`. If the tests that drop databases by a prefix name \
         it in another way now, read that way here."
    );
    for (name, at) in &names {
        for (other, other_at) in &names {
            if at != other_at && other.starts_with(name.as_str()) {
                broken.push(format!(
                    "{at} names a `Deployment` `{name}`, and {other_at} names one `{other}`, \
                     which starts with it. On a database server, the setup of a test drops each \
                     database whose name starts with its prefix, so the two tests drop each \
                     other's databases now and then. Rename one, so that neither name starts the \
                     other."
                ));
            }
        }
    }

    assert!(broken.is_empty(), "\n{}\n", broken.join("\n"));
}

#[test]
fn each_crate_has_the_lints_of_the_library() {
    let lints = |text: &str| {
        let start = text.find("#![warn(").expect("the lints of the library");
        let end = start + text[start..].find(")]").expect("the end of the lints");
        text[start..end].to_owned()
    };
    let library = fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/src/lib.rs"))
        .expect("src/lib.rs is readable");
    let differ: Vec<_> = crates()
        .into_iter()
        .filter(|krate| lints(&krate.lib) != lints(&library))
        .map(|krate| format!("crates/{}/src/lib.rs", krate.folder))
        .collect();

    assert!(
        differ.is_empty(),
        "\nThe lints at the top of {} differ from those of src/lib.rs. Give each library crate \
         the same list.\n",
        differ.join(", "),
    );
}

#[test]
fn the_lock_of_0_1_ends_with_0_2() {
    let version = env!("CARGO_PKG_VERSION");
    let mut parts = version.split('.').map(str::parse::<u64>);
    let (Some(Ok(major)), Some(Ok(minor))) = (parts.next(), parts.next()) else {
        panic!("\nThe version {version} in Cargo.toml has no major and minor number.\n");
    };
    let database = fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/src/database.rs"))
        .expect("src/database.rs is readable");
    let holds_the_lock_of_0_1 = database.contains("fn with_the_lock_of_0_1");

    assert!(
        (major, minor) < (0, 3) || !holds_the_lock_of_0_1,
        "\nThe version is {version}, and src/database.rs still takes the PostgreSQL lock of 0.1 \
         in `with_the_lock_of_0_1`. Only a rolling deploy from 0.1 needs it, and that deploy goes \
         to 0.2. Remove the function and its calls, the `LockOf01` step and the `deploy!` \
         scenarios of tests/lifecycle.rs, their entries in `AWAITS`, \
         `a_migrate_and_a_delete_wait_for_a_process_of_0_1_that_holds_the_database` and \
         `Deployment::hold_as_0_1` of tests/production.rs, and the rolling deploy line of \
         README.md.\n",
    );
}

#[test]
fn the_crates_of_crates_keep_the_framework_out() {
    let mut broken = Vec::new();
    for krate in crates() {
        let surface = krate.name.replace('-', "_");
        if !SURFACES.iter().any(|(name, ..)| *name == surface) {
            broken.push(format!(
                "crates/{} has no owner. Add `{surface}` to `SURFACES` in tests/architecture.rs, \
                 with the one module of src/ that uses it.",
                krate.folder,
            ));
        }
        for dependency in krate
            .dependencies
            .iter()
            .filter(|name| name.starts_with("laravel"))
        {
            broken.push(format!(
                "crates/{}/Cargo.toml depends on `{dependency}`. A crate of crates/ knows nothing \
                 of tenants or of the framework. Pass it what it needs from src/, or move the \
                 code that needs `{dependency}` to src/.",
                krate.folder,
            ));
        }
    }

    assert!(broken.is_empty(), "\n{}\n", broken.join("\n"));
}

fn layer(module: &str) -> usize {
    LAYERS
        .iter()
        .position(|layer| *layer == module)
        .unwrap_or(usize::MAX)
}

/// The paths in each file of `src/`, by module, with the line of each path.
struct Source {
    modules: BTreeMap<String, Vec<(Vec<String>, usize)>>,
    /// The module that each name of the crate root comes from, such as `central` from `tenant`.
    root: BTreeMap<String, String>,
}

impl Source {
    fn read() -> Self {
        let mut modules = BTreeMap::new();
        let mut root = BTreeMap::new();
        for (module, text) in files() {
            let file = syn::parse_file(&text).expect("a file of src/ parses");
            if module == "lib" {
                root = root_names(&file);
            }
            let mut paths = Paths::default();
            paths.visit_file(&file);
            modules.insert(module, paths.found);
        }

        Self { modules, root }
    }

    /// Each use of one module by another, with the first line of it.
    fn uses(&self) -> BTreeMap<(String, String), usize> {
        let mut uses = BTreeMap::new();
        for (from, paths) in self.modules.iter().filter(|(module, _)| *module != "lib") {
            for (path, line) in paths {
                if let Some(to) = self.owner(path)
                    && to != *from
                {
                    let first = uses.entry((from.clone(), to)).or_insert(*line);
                    *first = (*first).min(*line);
                }
            }
        }
        uses
    }

    /// The module that a path through the crate root names. `None` for an item of the root.
    fn owner(&self, path: &[String]) -> Option<String> {
        let [first, name, ..] = path else {
            return None;
        };
        if first != "crate" {
            return None;
        }
        if LAYERS.contains(&name.as_str()) {
            return Some(name.clone());
        }
        self.root.get(name).cloned()
    }
}

/// Each file of `src/`, by its module, with its text.
fn files() -> Vec<(String, String)> {
    let src = concat!(env!("CARGO_MANIFEST_DIR"), "/src");
    let mut files = Vec::new();
    for entry in fs::read_dir(src).expect("src/ is readable") {
        let path = entry.expect("src/ is readable").path();
        let module = path
            .file_stem()
            .expect("a file")
            .to_string_lossy()
            .into_owned();
        let text = fs::read_to_string(&path).expect("a file of src/ is readable");
        files.push((module, text));
    }
    files
}

/// Each file of the library crates, as `src/tenant.rs`, with its text.
fn library_files() -> Vec<(String, String)> {
    let crates = crates()
        .into_iter()
        .map(|krate| (format!("crates/{}/src/lib.rs", krate.folder), krate.lib));
    files()
        .into_iter()
        .map(|(module, text)| (format!("src/{module}.rs"), text))
        .chain(crates)
        .collect()
}

/// A crate of `crates/`.
struct Crate {
    folder: String,
    name: String,
    /// The names in the `[dependencies]` table of its `Cargo.toml`.
    dependencies: Vec<String>,
    lib: String,
}

/// Each crate of `crates/`. Its code is in `src/lib.rs` alone.
fn crates() -> Vec<Crate> {
    let root = concat!(env!("CARGO_MANIFEST_DIR"), "/crates");
    let mut crates = Vec::new();
    for entry in fs::read_dir(root).expect("crates/ is readable") {
        let path = entry.expect("crates/ is readable").path();
        let folder = path
            .file_name()
            .expect("a folder")
            .to_string_lossy()
            .into_owned();
        let manifest = fs::read_to_string(path.join("Cargo.toml"))
            .unwrap_or_else(|_| panic!("crates/{folder}/Cargo.toml is readable"));
        let sources: Vec<_> = fs::read_dir(path.join("src"))
            .unwrap_or_else(|_| panic!("crates/{folder}/src is readable"))
            .map(|entry| entry.expect("a file").file_name())
            .collect();
        assert_eq!(
            sources,
            ["lib.rs"],
            "crates/{folder}/src has more files than lib.rs. The rules of tests/architecture.rs \
             read lib.rs alone. Keep the crate in one file, or teach `crates()` to read the others."
        );
        let lib = fs::read_to_string(path.join("src/lib.rs")).expect("lib.rs is readable");
        let name = manifest
            .lines()
            .find_map(|line| line.strip_prefix("name = \""))
            .and_then(|name| name.strip_suffix('"'))
            .unwrap_or_else(|| panic!("crates/{folder}/Cargo.toml has a name"))
            .to_owned();
        let dependencies = manifest
            .split("\n[")
            .find_map(|table| table.strip_prefix("dependencies]"))
            .unwrap_or_default()
            .lines()
            .filter_map(|line| line.split_once('=').map(|(name, _)| name.trim().to_owned()))
            .collect();
        crates.push(Crate {
            folder,
            name,
            dependencies,
            lib,
        });
    }
    crates
}

/// Each `//` comment of the library crates, as `src/tenant.rs:12`. A doc comment doesn't count,
/// and neither does `//` in a string.
fn comments() -> Vec<String> {
    let mut found = Vec::new();
    for (file, text) in library_files() {
        let tokens: TokenStream = text.parse().expect("a file of src/ lexes");
        let mut literals = Vec::new();
        literal_spans(tokens, &mut literals);
        let in_a_literal = |at: LineColumn| {
            let at = (at.line, at.column);
            literals
                .iter()
                .any(|(start, end)| (start.line, start.column) <= at && at < (end.line, end.column))
        };
        for (index, line) in text.lines().enumerate() {
            let is_a_comment = |&(at, _): &(usize, &str)| {
                let doc = line[at + 2..].starts_with(['/', '!']) || line[..at].ends_with('/');
                let column = line[..at].chars().count();
                !doc && !in_a_literal(LineColumn {
                    line: index + 1,
                    column,
                })
            };
            if line.match_indices("//").any(|found| is_a_comment(&found)) {
                found.push(format!("{file}:{}", index + 1));
            }
        }
    }
    found
}

/// Adds the start and the end of each literal in `tokens` to `spans`.
fn literal_spans(tokens: TokenStream, spans: &mut Vec<(LineColumn, LineColumn)>) {
    for token in tokens {
        match token {
            TokenTree::Group(group) => literal_spans(group.stream(), spans),
            TokenTree::Literal(literal) => {
                spans.push((literal.span().start(), literal.span().end()));
            }
            TokenTree::Ident(_) | TokenTree::Punct(_) => {}
        }
    }
}

/// The names that `lib.rs` takes from its modules, such as `pub use self::tenant::run`.
fn root_names(lib: &syn::File) -> BTreeMap<String, String> {
    let mut names = BTreeMap::new();
    for item in &lib.items {
        match item {
            Item::Use(item) => {
                for path in expand(&item.tree) {
                    if let [first, module, .., name] = path.as_slice()
                        && first == "self"
                    {
                        names.insert(name.clone(), module.clone());
                    }
                }
            }
            Item::Mod(item) => {
                let uses = item.content.iter().flat_map(|(_, items)| items);
                for path in uses.filter_map(|item| match item {
                    Item::Use(item) => Some(expand(&item.tree)),
                    _ => None,
                }) {
                    if let Some([_, module, ..]) = path.first().map(Vec::as_slice) {
                        names.insert(item.ident.to_string(), module.clone());
                    }
                }
            }
            _ => {}
        }
    }
    names
}

/// Each path that a `use` item names, such as `crate::tenant::Id` in `use crate::tenant::{Id}`.
fn expand(tree: &UseTree) -> Vec<Vec<String>> {
    fn walk(tree: &UseTree, prefix: &mut Vec<String>, paths: &mut Vec<Vec<String>>) {
        let mut leaf = |name: String| {
            let mut path = prefix.clone();
            path.push(name);
            paths.push(path);
        };
        match tree {
            UseTree::Path(tree) => {
                prefix.push(tree.ident.to_string());
                walk(&tree.tree, prefix, paths);
                prefix.pop();
            }
            UseTree::Name(tree) => leaf(tree.ident.to_string()),
            UseTree::Rename(tree) => leaf(tree.ident.to_string()),
            UseTree::Glob(_) => leaf("*".to_owned()),
            UseTree::Group(group) => {
                for tree in &group.items {
                    walk(tree, prefix, paths);
                }
            }
        }
    }

    let mut paths = Vec::new();
    walk(tree, &mut Vec::new(), &mut paths);
    paths
}

/// Collects each path of a file: in `use` items, in code, and in the tokens of macro calls.
#[derive(Default)]
struct Paths {
    /// How many `mod` blocks deep the visit is.
    depth: usize,
    found: Vec<(Vec<String>, usize)>,
}

impl Paths {
    fn add(&mut self, mut path: Vec<String>, line: usize) {
        if path.first().is_some_and(|first| first == "super") {
            // Inside a `mod` block, `super` is the module itself. At the top, it is the root.
            if self.depth > 0 {
                return;
            }
            path[0] = "crate".to_owned();
        }
        self.found.push((path, line));
    }

    fn add_tokens(&mut self, tokens: TokenStream) {
        let tokens: Vec<TokenTree> = tokens.into_iter().collect();
        let mut at = 0;
        while let Some(token) = tokens.get(at) {
            at += 1;
            match token {
                TokenTree::Group(group) => self.add_tokens(group.stream()),
                TokenTree::Ident(first) => {
                    let mut path = vec![first.to_string()];
                    while let (Some(TokenTree::Punct(a)), Some(TokenTree::Punct(b))) =
                        (tokens.get(at), tokens.get(at + 1))
                        && a.as_char() == ':'
                        && b.as_char() == ':'
                        && let Some(TokenTree::Ident(next)) = tokens.get(at + 2)
                    {
                        path.push(next.to_string());
                        at += 3;
                    }
                    if path.len() > 1 {
                        self.add(path, first.span().start().line);
                    }
                }
                TokenTree::Punct(_) | TokenTree::Literal(_) => {}
            }
        }
    }
}

impl<'ast> Visit<'ast> for Paths {
    fn visit_item_mod(&mut self, item: &'ast syn::ItemMod) {
        self.depth += 1;
        visit::visit_item_mod(self, item);
        self.depth -= 1;
    }

    fn visit_item_use(&mut self, item: &'ast syn::ItemUse) {
        let line = item.span().start().line;
        for path in expand(&item.tree) {
            self.add(path, line);
        }
    }

    fn visit_path(&mut self, path: &'ast syn::Path) {
        let segments = path
            .segments
            .iter()
            .map(|segment| segment.ident.to_string());
        self.add(segments.collect(), path.span().start().line);
        visit::visit_path(self, path);
    }

    fn visit_macro(&mut self, mac: &'ast syn::Macro) {
        visit::visit_macro(self, mac);
        self.add_tokens(mac.tokens.clone());
    }
}

/// What tests/lifecycle.rs says of src/.
struct Model {
    /// Each `module::function` or `module::Type::method` of src/ in a doc of the model.
    named: BTreeSet<String>,
    /// Its `AWAITS`: each function, with the calls that it awaits, as `Functions` finds them.
    awaits: BTreeMap<String, Vec<String>>,
    /// Its `OUTSIDE_THE_MODEL`: each function, with why the model has no step in it.
    outside: BTreeMap<String, String>,
}

impl Model {
    fn read() -> Self {
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/lifecycle.rs");
        let text = fs::read_to_string(path).expect("tests/lifecycle.rs is readable");
        let docs: Vec<&str> = text
            .lines()
            .filter(|line| line.trim_start().starts_with("//"))
            .collect();
        let named: BTreeSet<String> = docs
            .join("\n")
            .split('`')
            .skip(1)
            .step_by(2)
            .filter(|path| {
                let mut segments = path.split("::");
                let module = segments.next().unwrap_or_default();
                let rest: Vec<_> = segments.collect();
                LAYERS.contains(&module)
                    && (1..=2).contains(&rest.len())
                    && rest.iter().all(|segment| {
                        !segment.is_empty()
                            && segment.chars().all(|c| c == '_' || c.is_alphanumeric())
                    })
            })
            .map(str::to_owned)
            .collect();
        assert!(
            !named.is_empty(),
            "tests/lifecycle.rs names no function of src/"
        );

        let file = syn::parse_file(&text).expect("tests/lifecycle.rs parses");
        let awaits = pairs(&file, "AWAITS")
            .into_iter()
            .map(|(name, awaits)| {
                let awaits = array(awaits, "an entry of `AWAITS`")
                    .into_iter()
                    .map(string);
                (name, awaits.collect())
            })
            .collect();
        let outside = pairs(&file, "OUTSIDE_THE_MODEL")
            .into_iter()
            .map(|(name, why)| (name, string(why)))
            .collect();

        Self {
            named,
            awaits,
            outside,
        }
    }
}

/// The entries of `const name: &[(&str, ..)]` in `file`, each with its string first.
fn pairs<'a>(file: &'a syn::File, name: &str) -> Vec<(String, &'a syn::Expr)> {
    let list = file
        .items
        .iter()
        .find_map(|item| match item {
            Item::Const(item) if item.ident == name => Some(&*item.expr),
            _ => None,
        })
        .unwrap_or_else(|| panic!("tests/lifecycle.rs has `const {name}`"));
    array(list, &format!("`{name}`"))
        .iter()
        .map(|entry| match entry {
            syn::Expr::Tuple(tuple) if tuple.elems.len() == 2 => {
                (string(&tuple.elems[0]), &tuple.elems[1])
            }
            _ => panic!("an entry of `{name}` is a pair"),
        })
        .collect()
}

/// The elements of `&[...]`. `what` names `expr` in the panic when it is something else.
fn array<'a>(expr: &'a syn::Expr, what: &str) -> Vec<&'a syn::Expr> {
    if let syn::Expr::Reference(reference) = expr
        && let syn::Expr::Array(array) = &*reference.expr
    {
        return array.elems.iter().collect();
    }
    panic!("{what} is `&[...]`");
}

/// The text of a string literal of tests/lifecycle.rs.
fn string(expr: &syn::Expr) -> String {
    match expr {
        syn::Expr::Lit(syn::ExprLit {
            lit: syn::Lit::Str(text),
            ..
        }) => text.value(),
        _ => panic!(
            "tests/lifecycle.rs:{} has no string where tests/architecture.rs reads one",
            expr.span().start().line
        ),
    }
}

/// A function of src/.
struct Function {
    /// The calls that it awaits, as `Functions` finds them.
    awaits: Vec<String>,
    /// Each `async fn` of src/ that it calls by its path, as `module::function`. A method call
    /// isn't there: the syntax doesn't say its type.
    calls: BTreeSet<String>,
}

/// Each function of src/, as `module::function` or `module::Type::method`. A method is there as
/// `module::method` too.
fn functions() -> BTreeMap<String, Function> {
    let files: Vec<(String, syn::File)> = files()
        .into_iter()
        .map(|(module, text)| {
            let file = syn::parse_file(&text).expect("a file of src/ parses");
            (module, file)
        })
        .collect();
    let visit = |asynchronous: &BTreeSet<String>| {
        let mut functions = Vec::new();
        for (module, file) in &files {
            let mut found = Functions {
                asynchronous: asynchronous.clone(),
                ..Functions::default()
            };
            found.visit_file(file);
            let found = found.found.into_iter();
            functions.extend(found.map(|(name, function)| (module.clone(), name, function)));
        }
        functions
    };
    let asynchronous: BTreeSet<String> = visit(&BTreeSet::new())
        .into_iter()
        .filter(|(.., function)| function.is_async)
        .map(|(module, name, _)| format!("{module}::{name}"))
        .collect();
    let bare = asynchronous
        .iter()
        .filter_map(|name| name.rsplit("::").next().map(str::to_owned))
        .collect();
    let root = files
        .iter()
        .find(|(module, _)| module == "lib")
        .map_or_default(|(_, lib)| root_names(lib));
    let imports: BTreeMap<&str, BTreeMap<String, String>> = files
        .iter()
        .map(|(module, file)| (module.as_str(), imports(file, &root)))
        .collect();

    visit(&bare)
        .into_iter()
        .map(|(module, name, found)| {
            let calls = found
                .paths
                .iter()
                .map(|path| resolve(path, &module, &imports[module.as_str()], &root))
                .filter(|call| asynchronous.contains(call))
                .collect();
            let function = Function {
                awaits: found.awaits,
                calls,
            };
            (format!("{module}::{name}"), function)
        })
        .collect()
}

/// The names that a file takes from the crate with `use crate::...`, each as
/// `module::function`, such as `tenant::central` for `central`.
fn imports(file: &syn::File, root: &BTreeMap<String, String>) -> BTreeMap<String, String> {
    let paths = file.items.iter().flat_map(|item| match item {
        Item::Use(item) => expand(&item.tree),
        _ => Vec::new(),
    });
    paths
        .filter_map(|path| match path.as_slice() {
            [first, ..] if first != "crate" => None,
            [_, name] => root
                .get(name)
                .map(|module| (name.clone(), format!("{module}::{name}"))),
            [_, rest @ .., name] => Some((name.clone(), format!("{}::{name}", rest.join("::")))),
            _ => None,
        })
        .collect()
}

/// The function of src/ that `path` names in `module`, as `module::function`.
fn resolve(
    path: &[String],
    module: &str,
    imports: &BTreeMap<String, String>,
    root: &BTreeMap<String, String>,
) -> String {
    match path {
        [first, name] if first == "crate" => root
            .get(name)
            .map_or_default(|module| format!("{module}::{name}")),
        [first, rest @ ..] if first == "crate" => rest.join("::"),
        [first, _, ..] if LAYERS.contains(&first.as_str()) => path.join("::"),
        [name] => imports
            .get(name)
            .cloned()
            .unwrap_or_else(|| format!("{module}::{name}")),
        _ => format!("{module}::{}", path.join("::")),
    }
}

/// The functions of a file, outside its tests, as `function` or `Type::method`. Each has the
/// calls that it awaits, in the order of the code: `prepare` for `prepare(tenant).await`,
/// `dispatch` for `event.dispatch().await`, and `central(free)` for `central(|| free(tenant))`.
/// A local variable is the call that it holds: `destroy` for `let gone = destroy(..); gone.await`.
/// A future of src/ in an argument is in the call too: `in_one_process(with_the_lock_of_0_1)` for
/// `let locked = with_the_lock_of_0_1(..); in_one_process(unlocked, &connection, locked).await`.
#[derive(Default)]
struct Functions {
    /// The name of each `async fn` of src/, without its module or type, such as `destroy`.
    asynchronous: BTreeSet<String>,
    found: BTreeMap<String, Found>,
    /// The function that the visit is in, innermost last.
    within: Vec<String>,
    /// For each function of `within`, the call that each of its local variables holds.
    locals: Vec<BTreeMap<String, Held>>,
    /// The type of the `impl` that the visit is in.
    of_type: Option<String>,
}

/// What `Functions` finds in one function.
#[derive(Default)]
struct Found {
    is_async: bool,
    awaits: Vec<String>,
    /// The path of each call, such as `["database", "destroy"]`. `Self` is the type of the `impl`.
    paths: Vec<Vec<String>>,
}

/// The call that a local variable holds.
struct Held {
    call: String,
    /// The call is of an `async fn` of src/, so the variable holds its future.
    future: bool,
}

impl Functions {
    fn enter(&mut self, name: String, is_async: bool) {
        self.found.entry(name.clone()).or_default().is_async = is_async;
        self.within.push(name);
        self.locals.push(BTreeMap::new());
    }

    fn leave(&mut self) {
        self.within.pop();
        self.locals.pop();
    }

    fn calls(&self) -> Calls<'_> {
        static NO_LOCALS: BTreeMap<String, Held> = BTreeMap::new();
        Calls {
            locals: self.locals.last().unwrap_or(&NO_LOCALS),
            asynchronous: &self.asynchronous,
        }
    }
}

/// Reads the calls in an expression of the function that the visit is in.
struct Calls<'a> {
    locals: &'a BTreeMap<String, Held>,
    asynchronous: &'a BTreeSet<String>,
}

impl Calls<'_> {
    /// The name of the call that `expr` awaits.
    fn awaited(&self, expr: &syn::Expr) -> String {
        match expr {
            syn::Expr::Call(call) => {
                let callee = match &*call.func {
                    syn::Expr::Path(path) => &path.path,
                    other => return self.awaited(other),
                };
                if let (true, Some(pinned)) = (is_a_pin(callee), call.args.first()) {
                    return self.awaited(pinned);
                }
                let inner: Vec<String> = call
                    .args
                    .iter()
                    .filter_map(|argument| match argument {
                        syn::Expr::Closure(closure) => Some(self.awaited(&closure.body)),
                        other => self.future(other),
                    })
                    .collect();
                if inner.is_empty() {
                    last(callee)
                } else {
                    format!("{}({})", last(callee), inner.join(", "))
                }
            }
            syn::Expr::MethodCall(call) => call.method.to_string(),
            syn::Expr::Path(path) => {
                let name = last(&path.path);
                match path.path.get_ident().and_then(|_| self.locals.get(&name)) {
                    Some(held) => held.call.clone(),
                    None => name,
                }
            }
            syn::Expr::Field(field) => match &field.member {
                syn::Member::Named(name) => name.to_string(),
                syn::Member::Unnamed(index) => index.index.to_string(),
            },
            syn::Expr::Paren(inner) => self.awaited(&inner.expr),
            syn::Expr::Async(_) => "async".to_owned(),
            syn::Expr::Block(block) => match block.block.stmts.last() {
                Some(syn::Stmt::Expr(last, None)) => self.awaited(last),
                _ => "_".to_owned(),
            },
            _ => "_".to_owned(),
        }
    }

    /// The name of the future of src/ that `expr` is: a call of an `async fn` of src/, pinned or
    /// not, or a local variable that holds one. `None` for any other value.
    fn future(&self, expr: &syn::Expr) -> Option<String> {
        match expr {
            syn::Expr::Paren(inner) => self.future(&inner.expr),
            syn::Expr::Call(call) => match &*call.func {
                syn::Expr::Path(path) if is_a_pin(&path.path) => {
                    call.args.first().and_then(|pinned| self.future(pinned))
                }
                syn::Expr::Path(path) if self.asynchronous.contains(&last(&path.path)) => {
                    Some(self.awaited(expr))
                }
                _ => None,
            },
            syn::Expr::Path(path) => path
                .path
                .get_ident()
                .and_then(|name| self.locals.get(&name.to_string()))
                .filter(|held| held.future)
                .map(|held| held.call.clone()),
            _ => None,
        }
    }
}

/// The last segment of `path`, such as `destroy` of `database::destroy`.
fn last(path: &syn::Path) -> String {
    path.segments
        .last()
        .map_or_default(|segment| segment.ident.to_string())
}

/// `Box::pin` or `pin::pin`, whose future is its argument's.
fn is_a_pin(path: &syn::Path) -> bool {
    path.segments.len() == 2 && last(path) == "pin"
}

/// The name of each `Deployment::new` of a test file, with its line. `None` for a name that isn't a
/// string literal.
#[derive(Default)]
struct Deployments(Vec<(Option<String>, usize)>);

impl Visit<'_> for Deployments {
    fn visit_expr_call(&mut self, call: &syn::ExprCall) {
        if let syn::Expr::Path(callee) = &*call.func {
            let segments: Vec<String> = callee
                .path
                .segments
                .iter()
                .map(|segment| segment.ident.to_string())
                .collect();
            if segments.ends_with(&["Deployment".to_owned(), "new".to_owned()]) {
                let name = match call.args.first() {
                    Some(syn::Expr::Lit(syn::ExprLit {
                        lit: syn::Lit::Str(name),
                        ..
                    })) => Some(name.value()),
                    _ => None,
                };
                self.0.push((name, call.span().start().line));
            }
        }
        visit::visit_expr_call(self, call);
    }
}

/// The line of each doc comment on an item that isn't `pub`. A variant, and an item of a trait or
/// of a trait's impl, is as public as its enum or its trait.
#[derive(Default)]
struct PrivateDocs(Vec<usize>);

impl PrivateDocs {
    fn docs(&mut self, attributes: &[syn::Attribute], visibility: &syn::Visibility) {
        if matches!(visibility, syn::Visibility::Public(_)) {
            return;
        }
        let docs = attributes.iter().filter(|attribute| {
            attribute.path().is_ident("doc") && matches!(attribute.style, syn::AttrStyle::Outer)
        });
        self.0.extend(docs.map(|doc| doc.span().start().line));
    }

    fn fields(&mut self, fields: &syn::Fields, visibility: Option<&syn::Visibility>) {
        for field in fields {
            self.docs(&field.attrs, visibility.unwrap_or(&field.vis));
        }
    }
}

impl Visit<'_> for PrivateDocs {
    fn visit_item(&mut self, item: &Item) {
        let private = syn::Visibility::Inherited;
        match item {
            Item::Const(item) => self.docs(&item.attrs, &item.vis),
            Item::Fn(item) => self.docs(&item.attrs, &item.vis),
            Item::Mod(item) => self.docs(&item.attrs, &item.vis),
            Item::Static(item) => self.docs(&item.attrs, &item.vis),
            Item::Type(item) => self.docs(&item.attrs, &item.vis),
            Item::Use(item) => self.docs(&item.attrs, &item.vis),
            Item::Macro(item) => self.docs(&item.attrs, &private),
            Item::Struct(item) => {
                self.docs(&item.attrs, &item.vis);
                self.fields(&item.fields, None);
            }
            Item::Enum(item) => {
                self.docs(&item.attrs, &item.vis);
                for variant in &item.variants {
                    self.docs(&variant.attrs, &item.vis);
                    self.fields(&variant.fields, Some(&item.vis));
                }
            }
            Item::Trait(item) => {
                self.docs(&item.attrs, &item.vis);
                for inner in &item.items {
                    let attributes = match inner {
                        syn::TraitItem::Const(inner) => &inner.attrs,
                        syn::TraitItem::Fn(inner) => &inner.attrs,
                        syn::TraitItem::Type(inner) => &inner.attrs,
                        _ => continue,
                    };
                    self.docs(attributes, &item.vis);
                }
            }
            Item::Impl(item) if item.trait_.is_none() => {
                for inner in &item.items {
                    match inner {
                        syn::ImplItem::Const(inner) => self.docs(&inner.attrs, &inner.vis),
                        syn::ImplItem::Fn(inner) => self.docs(&inner.attrs, &inner.vis),
                        syn::ImplItem::Type(inner) => self.docs(&inner.attrs, &inner.vis),
                        _ => {}
                    }
                }
            }
            _ => {}
        }
        visit::visit_item(self, item);
    }
}

impl Visit<'_> for Functions {
    fn visit_item_mod(&mut self, item: &syn::ItemMod) {
        if item.ident != "tests" {
            visit::visit_item_mod(self, item);
        }
    }

    fn visit_item_impl(&mut self, item: &syn::ItemImpl) {
        let of_type = match &*item.self_ty {
            syn::Type::Path(path) => path.path.segments.last().map(|last| last.ident.to_string()),
            _ => None,
        };
        let outer = std::mem::replace(&mut self.of_type, of_type);
        visit::visit_item_impl(self, item);
        self.of_type = outer;
    }

    fn visit_item_fn(&mut self, item: &syn::ItemFn) {
        self.enter(item.sig.ident.to_string(), item.sig.asyncness.is_some());
        visit::visit_item_fn(self, item);
        self.leave();
    }

    fn visit_impl_item_fn(&mut self, item: &syn::ImplItemFn) {
        let name = item.sig.ident.to_string();
        self.found.entry(name.clone()).or_default();
        let name = match &self.of_type {
            Some(of_type) => format!("{of_type}::{name}"),
            None => name,
        };
        self.enter(name, item.sig.asyncness.is_some());
        visit::visit_impl_item_fn(self, item);
        self.leave();
    }

    fn visit_local(&mut self, local: &syn::Local) {
        visit::visit_local(self, local);
        if let (syn::Pat::Ident(variable), Some(init)) = (&local.pat, &local.init) {
            let calls = self.calls();
            let held = Held {
                call: calls.awaited(&init.expr),
                future: calls.future(&init.expr).is_some(),
            };
            if let Some(locals) = self.locals.last_mut() {
                locals.insert(variable.ident.to_string(), held);
            }
        }
    }

    fn visit_expr_await(&mut self, expr: &syn::ExprAwait) {
        if let Some(function) = self.within.last() {
            let call = self.calls().awaited(&expr.base);
            let found = self.found.entry(function.clone()).or_default();
            found.awaits.push(call);
        }
        visit::visit_expr_await(self, expr);
    }

    fn visit_expr_call(&mut self, call: &syn::ExprCall) {
        if let (syn::Expr::Path(callee), Some(function)) = (&*call.func, self.within.last()) {
            let mut path: Vec<String> = callee
                .path
                .segments
                .iter()
                .map(|segment| segment.ident.to_string())
                .collect();
            if let (Some(first), Some(of_type)) = (path.first_mut(), &self.of_type)
                && first == "Self"
            {
                first.clone_from(of_type);
            }
            let found = self.found.entry(function.clone()).or_default();
            found.paths.push(path);
        }
        visit::visit_expr_call(self, call);
    }
}
