//! Rules for the shape of `src/`, read from its syntax. Each failure says how to fix it.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;

use proc_macro2::{LineColumn, TokenStream, TokenTree};
use syn::spanned::Spanned;
use syn::visit::{self, Visit};
use syn::{Item, UseTree};

/// The modules of `src/`, from the bottom layer up. A module uses only the modules below it.
const LAYERS: [&str; 8] = [
    "tenant",
    "host",
    "guard",
    "database",
    "registry",
    "identify",
    "impersonation",
    "commands",
];

/// The framework's surfaces, and the only modules that use each one.
const SURFACES: [(&str, &[&str], &str); 7] = [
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
        let Some(code) = functions.get(name) else {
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
}

impl Model {
    fn read() -> Self {
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/lifecycle.rs");
        let text = fs::read_to_string(path).expect("tests/lifecycle.rs is readable");
        let named: BTreeSet<String> = text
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
        let awaits = file
            .items
            .iter()
            .find_map(|item| match item {
                Item::Const(item) if item.ident == "AWAITS" => Some(&*item.expr),
                _ => None,
            })
            .expect("tests/lifecycle.rs has `const AWAITS`");
        let strings = |expr: &syn::Expr| -> Vec<String> {
            let syn::Expr::Reference(reference) = expr else {
                panic!("an entry of `AWAITS` is `&[...]`");
            };
            let syn::Expr::Array(array) = &*reference.expr else {
                panic!("an entry of `AWAITS` is `&[...]`");
            };
            array
                .elems
                .iter()
                .map(|element| match element {
                    syn::Expr::Lit(syn::ExprLit {
                        lit: syn::Lit::Str(text),
                        ..
                    }) => text.value(),
                    _ => panic!("`AWAITS` holds strings"),
                })
                .collect()
        };
        let syn::Expr::Reference(reference) = awaits else {
            panic!("`AWAITS` is `&[...]`");
        };
        let syn::Expr::Array(entries) = &*reference.expr else {
            panic!("`AWAITS` is `&[...]`");
        };
        let awaits = entries
            .elems
            .iter()
            .map(|entry| match entry {
                syn::Expr::Tuple(tuple) if tuple.elems.len() == 2 => {
                    let name = match &tuple.elems[0] {
                        syn::Expr::Lit(syn::ExprLit {
                            lit: syn::Lit::Str(name),
                            ..
                        }) => name.value(),
                        _ => panic!("an entry of `AWAITS` starts with a function's name"),
                    };
                    (name, strings(&tuple.elems[1]))
                }
                _ => panic!("an entry of `AWAITS` is `(name, &[awaits])`"),
            })
            .collect();

        Self { named, awaits }
    }
}

/// Each function of src/, as `module::function` or `module::Type::method`, with the calls that it
/// awaits. A method is there as `module::method` too.
fn functions() -> BTreeMap<String, Vec<String>> {
    let mut functions = BTreeMap::new();
    for (module, text) in files() {
        let mut found = Functions::default();
        found.visit_file(&syn::parse_file(&text).expect("a file of src/ parses"));
        functions.extend(
            found
                .found
                .into_iter()
                .map(|(name, awaits)| (format!("{module}::{name}"), awaits)),
        );
    }
    functions
}

/// The functions of a file, outside its tests, as `function` or `Type::method`. Each has the
/// calls that it awaits, in the order of the code: `prepare` for `prepare(tenant).await`,
/// `dispatch` for `event.dispatch().await`, and `central(free)` for `central(|| free(tenant))`.
/// A local variable is the call that it holds: `destroy` for `let gone = destroy(..); gone.await`.
#[derive(Default)]
struct Functions {
    found: BTreeMap<String, Vec<String>>,
    /// The function that the visit is in, innermost last.
    within: Vec<String>,
    /// For each function of `within`, the call that each of its local variables holds.
    locals: Vec<BTreeMap<String, String>>,
    /// The type of the `impl` that the visit is in.
    of_type: Option<String>,
}

impl Functions {
    fn enter(&mut self, name: String) {
        self.found.entry(name.clone()).or_default();
        self.within.push(name);
        self.locals.push(BTreeMap::new());
    }

    fn leave(&mut self) {
        self.within.pop();
        self.locals.pop();
    }
}

/// The name of the call that `expr` awaits. `locals` holds the call of each local variable.
fn awaited(expr: &syn::Expr, locals: &BTreeMap<String, String>) -> String {
    let awaited = |expr: &syn::Expr| awaited(expr, locals);
    let last = |path: &syn::Path| {
        path.segments
            .last()
            .map_or_default(|segment| segment.ident.to_string())
    };
    match expr {
        syn::Expr::Call(call) => {
            let callee = match &*call.func {
                syn::Expr::Path(path) => path.path.clone(),
                other => return awaited(other),
            };
            let is_a_pin = callee.segments.len() == 2 && last(&callee) == "pin";
            if let (true, Some(pinned)) = (is_a_pin, call.args.first()) {
                return awaited(pinned);
            }
            let closure = call.args.iter().find_map(|argument| match argument {
                syn::Expr::Closure(closure) => Some(awaited(&closure.body)),
                _ => None,
            });
            match closure {
                Some(inner) => format!("{}({inner})", last(&callee)),
                None => last(&callee),
            }
        }
        syn::Expr::MethodCall(call) => call.method.to_string(),
        syn::Expr::Path(path) => {
            let name = last(&path.path);
            match path.path.get_ident().and_then(|_| locals.get(&name)) {
                Some(call) => call.clone(),
                None => name,
            }
        }
        syn::Expr::Field(field) => match &field.member {
            syn::Member::Named(name) => name.to_string(),
            syn::Member::Unnamed(index) => index.index.to_string(),
        },
        syn::Expr::Paren(inner) => awaited(&inner.expr),
        syn::Expr::Async(_) => "async".to_owned(),
        syn::Expr::Block(block) => match block.block.stmts.last() {
            Some(syn::Stmt::Expr(last, None)) => awaited(last),
            _ => "_".to_owned(),
        },
        _ => "_".to_owned(),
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
        self.enter(item.sig.ident.to_string());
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
        self.enter(name);
        visit::visit_impl_item_fn(self, item);
        self.leave();
    }

    fn visit_local(&mut self, local: &syn::Local) {
        visit::visit_local(self, local);
        if let (syn::Pat::Ident(variable), Some(init), Some(locals)) =
            (&local.pat, &local.init, self.locals.last())
        {
            let call = awaited(&init.expr, locals);
            if let Some(locals) = self.locals.last_mut() {
                locals.insert(variable.ident.to_string(), call);
            }
        }
    }

    fn visit_expr_await(&mut self, expr: &syn::ExprAwait) {
        if let (Some(function), Some(locals)) = (self.within.last(), self.locals.last()) {
            let call = awaited(&expr.base, locals);
            self.found.entry(function.clone()).or_default().push(call);
        }
        visit::visit_expr_await(self, expr);
    }
}
