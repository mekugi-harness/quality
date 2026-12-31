use kagami::config::KagamiConfig;
use kagami::graph::CodeGraph;
use kagami::graph::dead::{DeadKinds, DeadOptions, DeadScope, analyze_dead};
use kagami::ir::IrNode;
use kagami::ir::normalize::{NormalizeOptions, normalize_func};
use kagami::ir::similar::pair_similarity;
use kagami::lang;
use kagami::model::{Confidence, Language};
use kagami::walker::discover_files;
use std::fs;
use tempfile::TempDir;

#[test]
fn test_go_package_qualified_cobra_and_shadowing() {
    let dir = TempDir::new().unwrap();
    let root = dir.path();

    fs::create_dir_all(root.join("cmd/app")).unwrap();
    fs::create_dir_all(root.join("internal/launch")).unwrap();
    fs::create_dir_all(root.join("internal/fmt")).unwrap();
    fs::write(
        root.join("cmd/app/main.go"),
        "package main\n\nimport (\n    \"fmt\"\n    \"proj/internal/launch\"\n)\n\nfunc main() {\n    fmt.Println(\"hi\")\n    launch.Run()\n}\n",
    )
    .unwrap();
    fs::write(
        root.join("internal/fmt/fake.go"),
        "package fmt\n\nfunc Println(s string) {}\n",
    )
    .unwrap();
    fs::write(
        root.join("internal/launch/run.go"),
        "package launch\n\ntype Command struct {\n    RunE func() error\n}\n\nfunc Run() {\n    _ = Command{RunE: runWorker}\n    register(onHook)\n    shadowed := 1\n    useVal(shadowed)\n}\n\nfunc runWorker() error { return nil }\nfunc onHook() {}\nfunc register(fn func()) { fn() }\nfunc useVal(v int) {}\nfunc shadowed() {}\nfunc trulyDead() {}\n",
    )
    .unwrap();

    let cfg = KagamiConfig::load(root).unwrap();
    let ignores = cfg.build_ignore_globset().unwrap();
    let files = discover_files(root, &ignores, None).unwrap();
    let graph = CodeGraph::build(root, &files, false).unwrap();

    let dead = analyze_dead(
        &graph,
        &DeadOptions {
            scope: DeadScope::Prod,
            langs: None,
            allowlist: Default::default(),
            include_clusters: true,
            path_filter: None,
            exact_paths: None,
            min_confidence: Confidence::Heuristic,
            kinds: DeadKinds::Callables,
        },
    );
    let dead_names: Vec<&str> = dead.symbols.iter().map(|s| s.symbol.as_str()).collect();
    assert!(
        !dead_names.contains(&"Run"),
        "launch.Run should be live via main()"
    );
    assert!(
        !dead_names.contains(&"runWorker"),
        "Cobra RunE callback should be live"
    );
    assert!(
        !dead_names.contains(&"onHook"),
        "callback arg should be live"
    );
    assert!(
        dead_names.contains(&"trulyDead"),
        "trulyDead should be flagged dead"
    );
    assert!(
        dead_names.contains(&"shadowed"),
        "local var 'shadowed' must not keep func shadowed() alive"
    );
    assert!(
        dead_names.contains(&"Println"),
        "stdlib fmt.Println must not keep local internal/fmt.Println alive"
    );
}

fn run_prod_dead(root: &std::path::Path) -> Vec<(String, String)> {
    let cfg = KagamiConfig::load(root).unwrap();
    let ignores = cfg.build_ignore_globset().unwrap();
    let files = discover_files(root, &ignores, None).unwrap();
    let graph = CodeGraph::build(root, &files, false).unwrap();
    let dead = analyze_dead(
        &graph,
        &DeadOptions {
            scope: DeadScope::Prod,
            langs: None,
            allowlist: Default::default(),
            include_clusters: true,
            path_filter: None,
            exact_paths: None,
            min_confidence: Confidence::Heuristic,
            kinds: DeadKinds::Callables,
        },
    );
    dead.symbols
        .into_iter()
        .map(|s| (s.file, s.symbol))
        .collect()
}

#[test]
fn test_svelte_live_vs_unused_setup_and_relative_import_alias() {
    let dir = TempDir::new().unwrap();
    let root = dir.path();

    fs::create_dir_all(root.join("src/routes/ui")).unwrap();
    fs::create_dir_all(root.join("src/legacy")).unwrap();
    fs::create_dir_all(root.join("src/components")).unwrap();

    fs::write(
        root.join("src/routes/+page.svelte"),
        r#"<script lang="ts">
import PrimaryButton from './ui/Button.svelte';
import './ui/Shared.svelte';
import type { Props } from './ui/TypeOnly.svelte';
const ready = liveSetup();
function liveSetup() { return true; }
const unusedArrow = () => deadArrowHelper();
function deadArrowHelper() {}
</script>
<PrimaryButton />
"#,
    )
    .unwrap();
    fs::write(
        root.join("src/routes/ui/Shared.svelte"),
        r#"<script module lang="ts">sharedModuleInit(); function sharedModuleInit() {}</script><script lang="ts">sharedInstanceDead(); function sharedInstanceDead() {}</script>
<div>Shared</div>
"#,
    )
    .unwrap();
    fs::write(
        root.join("src/routes/ui/TypeOnly.svelte"),
        r#"<script module lang="ts">
export type Props = { label: string };
typeOnlyInit();
function typeOnlyInit() {}
</script>
<div>TypeOnly</div>
"#,
    )
    .unwrap();
    fs::write(
        root.join("src/routes/ui/Button.svelte"),
        r#"<script lang="ts">
buttonInit();
function buttonInit() {}
</script>
<button>OK</button>
"#,
    )
    .unwrap();
    fs::write(
        root.join("src/legacy/Button.svelte"),
        r#"<script lang="ts">
legacyInit();
function legacyInit() {}
</script>
<button>Old</button>
"#,
    )
    .unwrap();
    fs::write(
        root.join("src/components/Orphan.svelte"),
        r#"<script lang="ts">
orphanSetup();
function orphanSetup() {}
</script>
<div>Unused</div>
"#,
    )
    .unwrap();

    let dead = run_prod_dead(root);
    let has = |file: &str, sym: &str| dead.iter().any(|(f, s)| f == file && s == sym);

    assert!(
        !has("src/routes/+page.svelte", "liveSetup"),
        "live route setup helper must stay alive"
    );
    assert!(
        !has("src/routes/ui/Button.svelte", "Button"),
        "imported relative Button.svelte must stay alive"
    );
    assert!(
        !has("src/routes/ui/Button.svelte", "buttonInit"),
        "imported Button setup helper must stay alive"
    );
    assert!(
        !has("src/routes/ui/Shared.svelte", "sharedModuleInit"),
        "statically imported <script module> setup helper must stay alive"
    );
    assert!(
        has("src/routes/ui/Shared.svelte", "sharedInstanceDead"),
        "unrendered same-line instance script helper must remain dead"
    );
    assert!(
        has("src/routes/ui/TypeOnly.svelte", "typeOnlyInit"),
        "type-only import must not keep <script module> helper alive"
    );

    assert!(
        has("src/routes/+page.svelte", "unusedArrow"),
        "uncalled arrow fn in live component should be dead"
    );
    assert!(
        has("src/routes/+page.svelte", "deadArrowHelper"),
        "helper only called by dead arrow fn should be dead"
    );
    assert!(
        has("src/legacy/Button.svelte", "Button"),
        "same-named legacy/Button.svelte must not be kept alive by ./ui/Button.svelte"
    );
    assert!(
        has("src/legacy/Button.svelte", "legacyInit"),
        "legacy Button setup helper should be dead"
    );
    assert!(
        has("src/components/Orphan.svelte", "Orphan"),
        "unused non-route component should be dead"
    );
    assert!(
        has("src/components/Orphan.svelte", "orphanSetup"),
        "unused component setup helper should be dead"
    );
}

#[test]
fn test_ts_js_exported_and_non_function_module_initializers() {
    let dir = TempDir::new().unwrap();
    let root = dir.path();

    fs::write(
        root.join("app.ts"),
        r#"export const app = initApp();
const cfg = loadCfg();
const { port = pickPort() } = {};
const runParen = (() => parenHelper());
runParen();
const withDef = (x = defaultArgHelper()) => x;
withDef();
class Widget { render() {} }
const widgets = { svelte: new Widget() };
widgets.svelte.render();
const unusedFn = () => deadFromClosure();
export const unusedExported = () => deadFromExportedClosure();
function initApp() { return 1; }
function loadCfg() { return 2; }
function pickPort() { return 8080; }
function parenHelper() {}
function defaultArgHelper() { return 1; }
function deadFromClosure() {}
function deadFromExportedClosure() {}
"#,
    )
    .unwrap();

    let dead = run_prod_dead(root);
    let has = |sym: &str| dead.iter().any(|(_, s)| s == sym);

    assert!(
        !has("initApp"),
        "exported non-function initializer must keep initApp alive"
    );
    assert!(
        !has("loadCfg"),
        "top-level non-function initializer must keep loadCfg alive"
    );
    assert!(
        !has("pickPort"),
        "destructuring default call must keep pickPort alive"
    );
    assert!(
        !has("parenHelper"),
        "called parenthesized arrow fn must keep parenHelper alive"
    );
    assert!(
        !has("defaultArgHelper"),
        "default parameter call must keep defaultArgHelper alive"
    );
    assert!(
        !has("Widget.render"),
        "widgets.svelte.render() must resolve to Widget.render"
    );
    assert!(has("unusedFn"), "uncalled arrow function should be dead");
    assert!(
        has("unusedExported"),
        "uncalled exported arrow function should be dead"
    );
    assert!(
        has("deadFromClosure"),
        "helper inside uncalled arrow function must be dead"
    );
    assert!(
        has("deadFromExportedClosure"),
        "helper inside uncalled exported arrow function must be dead"
    );
}

#[test]
fn test_go_package_var_closure_vs_init_call() {
    let dir = TempDir::new().unwrap();
    let root = dir.path();

    fs::write(
        root.join("main.go"),
        r#"package main

type Hooks struct {
    Run func()
}

var boot = initFoo()
var hooks = Hooks{Run: serveHook}
var lazyHandler = func() {
    deadInClosure()
}

func initFoo() int { return 1 }
func serveHook() {}
func deadInClosure() {}
func main() {
    hooks.Run()
}
"#,
    )
    .unwrap();

    let dead = run_prod_dead(root);
    let has = |sym: &str| dead.iter().any(|(_, s)| s == sym);

    assert!(
        !has("initFoo"),
        "package var with init call must keep initFoo alive"
    );
    assert!(
        !has("serveHook"),
        "callback in referenced package var hooks.Run() must stay alive"
    );
    assert!(
        has("deadInClosure"),
        "uncalled package var closure must not keep deadInClosure alive"
    );
}

#[test]
fn test_ir_go_bare_error_return_vs_fallback() {
    let src = r#"package demo

func bareErr() (res int, err error) {
    res, err = work()
    if err != nil {
        return
    }
    return res, nil
}

func explicitErr() (int, error) {
    res, err := work()
    if err != nil {
        return 0, err
    }
    return res, nil
}

func fallbackErr(fallback int) int {
    res, err := work()
    if err != nil {
        return fallback
    }
    return res
}
"#;
    let ext = lang::extract_file("err.go", Language::Go, src, "e1".into()).unwrap();
    assert_eq!(ext.ir_funcs.len(), 3);

    let norm_bare = normalize_func(&ext.ir_funcs[0], NormalizeOptions::default());
    let norm_fallback = normalize_func(&ext.ir_funcs[2], NormalizeOptions::default());

    fn has_propagate_err(n: &IrNode) -> bool {
        match n {
            IrNode::PropagateErr(_) => true,
            IrNode::Seq(items) => items.iter().any(has_propagate_err),
            IrNode::Branch {
                cond,
                then_br,
                else_br,
            } => {
                has_propagate_err(cond)
                    || has_propagate_err(then_br)
                    || else_br.as_deref().map(has_propagate_err).unwrap_or(false)
            }
            _ => false,
        }
    }

    assert!(
        has_propagate_err(&norm_bare),
        "bare return in if err != nil {{ return }} should normalize to PropagateErr, got {:?}",
        norm_bare
    );
    assert!(
        !has_propagate_err(&norm_fallback),
        "fallback return in if err != nil {{ return fallback }} must NOT normalize to PropagateErr, got {:?}",
        norm_fallback
    );

    let score = pair_similarity(&ext.ir_funcs[0], &ext.ir_funcs[1], false);
    assert!(
        score >= 0.9,
        "expected high similarity between Go bare error return and explicit error return, got {}",
        score
    );

    // TS/JS early exit (if (err != null) return;) must NOT be treated as Go named-return PropagateErr
    let ts_src = "function earlyExit(err: any) { if (err != null) { return; } work(); }\n";
    let ts_ext = lang::extract_file("exit.ts", Language::TypeScript, ts_src, "t1".into()).unwrap();
    let norm_ts = normalize_func(&ts_ext.ir_funcs[0], NormalizeOptions::default());
    assert!(
        !has_propagate_err(&norm_ts),
        "TS bare return must NOT normalize to PropagateErr, got {:?}",
        norm_ts
    );
}
