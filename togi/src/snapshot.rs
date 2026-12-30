//! Runs the build's own JavaScript in Bun with happy-dom and collects the DOM
//! of every story or route.

use crate::CheckArgs;
use anyhow::{Context, Result, bail};
use rayon::prelude::*;
use serde::Deserialize;
use std::collections::{HashMap, HashSet};
use std::fmt::Write as FmtWrite;
use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const RUNTIME: &str = include_str!("../runtime/dist/snapshot.js");
/// Bun starts and loads the bundle once per worker, so avoid tiny batches.
const BATCH: usize = 12;
/// How long a worker may take before it counts as stuck, for example in an
/// endless loop. Far above what a loaded machine needs.
const STARTUP: Duration = Duration::from_secs(60);
const PER_STORY: Duration = Duration::from_secs(15);

#[derive(Deserialize)]
struct Sheet {
    href: Option<String>,
    text: String,
}

#[derive(Deserialize)]
pub struct State {
    pub id: String,
    pub source: String,
    pub status: String,
    pub note: String,
    pub html: String,
    pub width: u32,
    css: Vec<Sheet>,
}

#[derive(Deserialize)]
struct Measurement {
    width: u32,
    properties: Vec<String>,
    html: String,
    css: Vec<Sheet>,
}

impl State {
    pub fn document(&self) -> String {
        document(&self.html, &self.css)
    }
}

fn document(html: &str, css: &[Sheet]) -> String {
    let mut document = String::from("<!doctype html>");
    // Scripts put attributes on `<head>`, so only its end tag is fixed text.
    let Some((head, body)) = html.split_once("</head>") else {
        document.push_str(html);
        return document;
    };
    document.push_str(head);
    for sheet in css {
        match &sheet.href {
            Some(href) => write!(document, "<link rel=\"stylesheet\" href=\"{href}\">"),
            None => write!(document, "<style>{}</style>", sheet.text),
        }
        .unwrap();
    }
    // Transitions would otherwise freeze on their first frame.
    document.push_str("<style>*,*::before,*::after{transition:none!important;animation-duration:0s!important;animation-delay:0s!important;animation-fill-mode:both!important}</style>");
    document.push_str("</head>");
    document.push_str(body);
    document
}

/// Reads the documents written by an earlier `--dump`, to try rule changes
/// without running the build's JavaScript again.
pub fn replay(dir: &Path) -> Result<Vec<State>> {
    let mut states = vec![];
    for entry in std::fs::read_dir(dir)? {
        let path = entry?.path();
        let name = path
            .file_stem()
            .unwrap_or_default()
            .to_string_lossy()
            .to_string();
        let Some((id, width)) = name.rsplit_once('@') else {
            continue;
        };
        if path.extension().is_some_and(|e| e == "html") {
            states.push(State {
                id: id.into(),
                source: String::new(),
                status: "rendered".into(),
                note: String::new(),
                html: std::fs::read_to_string(&path)?,
                width: width.parse()?,
                css: vec![],
            });
        }
    }
    Ok(states)
}

pub fn take(root: &Path, args: &CheckArgs, dark: bool) -> Result<Vec<State>> {
    let storybook = root.join("index.json").is_file() && root.join("iframe.html").is_file();
    if !storybook && !root.join("index.html").is_file() {
        bail!(
            "{} has neither a Storybook nor an index.html",
            root.display()
        );
    }
    let wanted = |id: &str| args.filter.as_deref().is_none_or(|text| id.contains(text));
    let mut story_order: HashMap<String, usize> = HashMap::new();
    let batches: Vec<Vec<serde_json::Value>> = if storybook {
        let index: serde_json::Value =
            serde_json::from_slice(&std::fs::read(root.join("index.json"))?)?;
        let entries = index["entries"]
            .as_object()
            .context("index.json has no entries")?;
        let stories: Vec<serde_json::Value> = entries
            .values()
            .filter(|entry| entry["type"] == "story" && entry["id"].as_str().is_some_and(wanted))
            .cloned()
            .collect();
        for (i, story) in stories.iter().enumerate() {
            if let Some(id) = story["id"].as_str() {
                story_order.insert(id.to_string(), i);
            }
        }
        // Interleave stories across workers so slow or timing-out stories from
        // the same component run in parallel instead of stalling one batch.
        let workers = rayon::current_num_threads().max(1);
        let num_batches = stories.len().div_ceil(BATCH).min(workers * 2).max(1);
        let mut buckets: Vec<Vec<serde_json::Value>> = vec![Vec::new(); num_batches];
        for (i, story) in stories.into_iter().enumerate() {
            buckets[i % num_batches].push(story);
        }
        buckets.into_iter().filter(|b| !b.is_empty()).collect()
    } else {
        args.routes
            .iter()
            .filter(|route| wanted(route))
            .enumerate()
            .map(|(i, route)| {
                story_order.insert(route.clone(), i);
                vec![serde_json::json!({ "id": route, "title": "", "name": route })]
            })
            .collect()
    };
    let script = std::env::temp_dir().join(format!("togi-{}.js", std::process::id()));
    std::fs::write(&script, RUNTIME)?;
    let render = |batches: &[Vec<serde_json::Value>], measure: bool| -> Result<Vec<State>> {
        let results: Vec<Result<Vec<State>>> = batches
            .par_iter()
            .map(|entries| {
                let job = serde_json::json!({
                    "root": root, "mode": if storybook { "storybook" } else { "app" }, "entries": entries,
                    "measure": measure, "widths": args.widths, "height": args.height, "dark": dark,
                    // The story clock includes time spent waiting on synchronous layouts.
                    "timeoutMs": if measure { 15000 } else { 5000 },
                });
                let limit = STARTUP + PER_STORY * entries.len() as u32;
                let (mut states, trouble) = run_batch(&script, job, limit)?;
                states.extend(missing(entries, &args.widths, &states, &trouble));
                Ok(states)
            })
            .collect();
        let mut states = Vec::new();
        for batch in results {
            states.extend(batch?);
        }
        Ok(states)
    };
    let mut states = render(&batches, false)?;
    // Most stories need no synchronous layout. Retry failed interactions in
    // isolation with live measurements, retaining the first snapshot if the
    // second attempt cannot finish.
    let late = |state: &State| matches!(state.status.as_str(), "timeout" | "play-failed");
    let again: HashSet<String> = states
        .iter()
        .filter(|s| late(s))
        .map(|s| s.id.clone())
        .collect();
    if storybook && !again.is_empty() {
        let alone: Vec<Vec<serde_json::Value>> = batches
            .into_iter()
            .flatten()
            .filter(|entry| entry["id"].as_str().is_some_and(|id| again.contains(id)))
            .map(|entry| vec![entry])
            .collect();
        let mut retries = render(&alone, true)?;
        if std::env::var_os("TOGI_DEBUG").is_some() {
            for state in retries.iter().filter(|s| s.status != "rendered") {
                eprintln!(
                    "retry {} @{}px: {} {}",
                    state.id, state.width, state.status, state.note
                );
            }
        }
        retries.retain(|s| s.status == "rendered" && !s.html.is_empty());
        let recovered: HashSet<_> = retries.iter().map(|s| (s.id.as_str(), s.width)).collect();
        states.retain(|s| !recovered.contains(&(s.id.as_str(), s.width)));
        states.extend(retries);
    }
    let _ = std::fs::remove_file(&script);
    // Restore original story order so layout chunks group sibling stories and
    // report ordering stays deterministic.
    states.sort_by_key(|state| {
        (
            story_order.get(&state.id).copied().unwrap_or(usize::MAX),
            args.widths
                .iter()
                .position(|&w| w == state.width)
                .unwrap_or(usize::MAX),
        )
    });
    Ok(states)
}

/// States the worker never delivered, so a crash is not mistaken for a pass.
fn missing(
    entries: &[serde_json::Value],
    widths: &[u32],
    states: &[State],
    trouble: &str,
) -> Vec<State> {
    let id = |entry: &serde_json::Value| entry["id"].as_str().unwrap_or_default().to_string();
    entries
        .iter()
        .flat_map(|entry| widths.iter().map(move |width| (id(entry), *width)))
        .filter(|(id, width)| !states.iter().any(|s| s.id == *id && s.width == *width))
        .map(|(id, width)| State {
            id,
            source: String::new(),
            status: "failed".into(),
            note: format!("@{width}px: {trouble}"),
            html: String::new(),
            width,
            css: vec![],
        })
        .collect()
}

/// Runs one worker. Returns what it rendered and how it ended.
fn run_batch(
    script: &Path,
    config: serde_json::Value,
    limit: Duration,
) -> Result<(Vec<State>, String)> {
    let job = config.to_string();
    let mut child = Command::new("bun")
        .arg(script)
        .arg(job.len().to_string())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .context("cannot start bun; install it from https://bun.sh")?;
    let mut input = child.stdin.take().expect("piped stdin");
    let stdout = child.stdout.take().expect("piped stdout");
    let reader = std::thread::spawn(move || {
        let _ = input.write_all(job.as_bytes());
        let measurements = config["measure"] == true;
        let cache =
            crate::layout::BuildCache::new(Path::new(config["root"].as_str().unwrap_or_default()));
        let fonts = std::cell::OnceCell::new();
        let mut states = Vec::new();
        // Ignore incomplete final records after a timeout or a worker crash.
        for line in BufReader::new(stdout).lines().map_while(Result::ok) {
            if let Some(request) = line.strip_prefix("measure ") {
                // A malformed synchronous request must close the channel.
                // Skipping it like a truncated snapshot would deadlock Bun.
                let Ok(request) = serde_json::from_str::<Measurement>(request) else {
                    break;
                };
                if !measurements {
                    break;
                }
                let boxes = crate::layout::measure(
                    &document(&request.html, &request.css),
                    &cache,
                    (
                        request.width,
                        config["height"].as_u64().unwrap_or(800) as u32,
                    ),
                    config["dark"] == true,
                    fonts.get_or_init(Default::default),
                    &request.properties,
                );
                let bytes = boxes.to_string();
                if input
                    .write_all(&(bytes.len() as u32).to_le_bytes())
                    .is_err()
                    || input.write_all(bytes.as_bytes()).is_err()
                {
                    break;
                }
            } else if let Ok(state) = serde_json::from_str::<State>(&line) {
                states.push(state);
            }
        }
        states
    });
    let deadline = Instant::now() + limit;
    let trouble = loop {
        if let Some(status) = child.try_wait()? {
            break format!("the page's process ended early ({status})");
        }
        if Instant::now() > deadline {
            child.kill()?;
            child.wait()?;
            break format!("the page did not finish within {}s", limit.as_secs());
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    let states = reader.join().expect("snapshot worker reader panicked");
    Ok((states, trouble))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(script: &str, limit: Duration) -> (Vec<State>, Vec<State>) {
        let file = std::env::temp_dir().join(format!(
            "togi-test-{}-{}.js",
            std::process::id(),
            limit.as_millis()
        ));
        std::fs::write(&file, script).unwrap();
        let (states, trouble) = run_batch(&file, serde_json::json!({}), limit).unwrap();
        std::fs::remove_file(&file).unwrap();
        let entries = [
            serde_json::json!({"id": "/ok"}),
            serde_json::json!({"id": "/broken"}),
        ];
        let lost = missing(&entries, &[1280], &states, &trouble);
        (states, lost)
    }

    const OK: &str = r#"console.log(JSON.stringify({id:"/ok",source:"",status:"rendered",note:"",html:"<p>",width:1280,css:[]}));"#;

    #[test]
    fn keeps_styles_when_the_head_has_attributes() {
        let state = State {
            id: "/".into(),
            source: String::new(),
            status: "rendered".into(),
            note: String::new(),
            html: r#"<html><head data-theme="dark"></head><body></body></html>"#.into(),
            width: 1280,
            css: vec![Sheet {
                href: None,
                text: "p{color:red}".into(),
            }],
        };
        assert!(state.document().contains("<style>p{color:red}</style>"));
    }

    #[test]
    fn captures_live_fields_and_responsive_layout_across_viewports() {
        let root = std::env::temp_dir().join(format!("togi-fields-{}", std::process::id()));
        std::fs::create_dir(&root).unwrap();
        std::fs::write(
            root.join("index.html"),
            r#"<html><head><title>Ignored</title><style>p{color:red}</style></head>
            <body><div class="box sb-wrapper">Ignored</div><p>Retained</p>
            <input value="initial"><input type="checkbox"><textarea>before</textarea>
            <script>
            // Scroll locks reserve this much space when an overlay opens.
            function measure() {
              const root = document.documentElement;
              document.body.dataset.viewport = root.clientWidth + 'x' + root.clientHeight;
              document.body.style.paddingRight = window.innerWidth - root.clientWidth + 'px';
            }
            measure();
            window.addEventListener('resize', measure);
            const wide = window.matchMedia('(min-width: 1024px)');
            const update = () => document.body.dataset.wide = wide.matches;
            update();
            wide.addEventListener('change', update);
            const ctx = document.createElement('canvas').getContext('2d');
            ctx.font = '600 14px sans-serif';
            document.body.dataset.wrap = ['語音轉錄與翻譯', 'English']
              .filter(label => ctx.measureText(label).width > 64).join(',');
            const [text, box] = document.querySelectorAll('input');
            text.value = 'after';
            box.checked = true;
            document.body.style.height = '100dvh';
            document.querySelector('textarea').value = 'one & two';
            new MutationObserver(() => document.querySelector('p').textContent = 'Mutated')
              .observe(text, {attributes: true});
            </script></body></html>"#,
        )
        .unwrap();
        let script = root.join("runtime.js");
        std::fs::write(&script, RUNTIME).unwrap();
        let job = serde_json::json!({
            "mode": "app", "entries": [{"id": "/"}], "root": root, "timeoutMs": 1500,
            "widths": [1280, 390, 1280], "height": 800, "dark": true,
        });
        let (states, trouble) = run_batch(&script, job, Duration::from_secs(20)).unwrap();
        std::fs::remove_dir_all(root).unwrap();
        assert_eq!(states.len(), 3, "{trouble}");
        for state in states {
            let html = state.document();
            assert!(html.contains("Retained"), "{html}");
            assert!(
                html.contains(&format!(r#"data-viewport="{}x800""#, state.width)),
                "{html}"
            );
            assert!(html.contains("padding-right: 0px"), "{html}");
            let wide = state.width >= 1024;
            assert!(html.contains(&format!(r#"data-wide="{wide}""#)), "{html}");
            assert!(html.contains(r#"data-wrap="語音轉錄與翻譯""#), "{html}");
            assert!(html.contains(r#"value="after""#));
            assert!(html.contains("checked"));
            assert!(html.contains("height: 100dvh"), "{html}");
            assert!(html.contains("one &amp; two"));
            assert!(html.contains("p{color:red}"));
            assert!(!html.contains("Ignored"));
        }
    }

    #[test]
    fn measures_live_boxes_and_preserves_only_open_popovers() {
        let root = std::env::temp_dir().join(format!("togi-layout-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(
            root.join("index.html"),
            r#"<!doctype html><html><head>
        <style>section { width: 50vw; height: 30px; --tone: red }</style></head>
        <body><section popover="manual">Open</section><aside popover="manual">Closed</aside>
        <input type="range" min="0" max="10" step="0.5" value="3"><textarea disabled></textarea>
        <script>
        const el = document.querySelector('section'), data = document.body.dataset;
        const slider = document.querySelector('input');
        slider.stepUp(3);
        data.slider = slider.value;
        data.enabled = document.querySelectorAll('input:enabled,textarea:enabled').length;
        data.mode = document.compatMode;
        const sizes = [el.clientWidth];
        el.showPopover();
        sizes.push(el.clientWidth);
        el.hidePopover();
        sizes.push(el.clientWidth);
        el.showPopover();
        sizes.push(el.clientWidth);
        data.sizes = sizes.join(',');
        data.initial = el.clientWidth;
        data.tone = getComputedStyle(el).getPropertyValue('--tone').trim();
        el.style.width = '80px';
        data.resized = el.getBoundingClientRect().width;
        new IntersectionObserver(([entry]) => data.visible = entry.isIntersecting).observe(el);
        const closed = document.querySelector('aside');
        closed.showPopover();
        closed.hidePopover();
        </script></body></html>"#,
        )
        .unwrap();
        let script = root.join("runtime.js");
        std::fs::write(&script, RUNTIME).unwrap();
        let job = serde_json::json!({
            "mode":"app", "entries":[{"id":"/"}], "root":root, "timeoutMs":2000,
            "measure":true, "widths":[640], "height":480, "dark":false,
        });
        let (states, trouble) = run_batch(&script, job, Duration::from_secs(20)).unwrap();
        std::fs::remove_dir_all(&root).unwrap();
        assert_eq!(states.len(), 1, "{trouble}");
        let html = states[0].document();
        for expected in [
            r#"data-slider="4.5""#,
            r#"data-enabled="1""#,
            r#"data-mode="CSS1Compat""#,
            r#"data-sizes="0,320,0,320""#,
            r#"data-initial="320""#,
            r#"data-resized="80""#,
            r#"data-visible="true""#,
            r#"data-tone="red""#,
            r#"<aside popover="manual">Closed"#,
        ] {
            assert!(html.contains(expected), "missing {expected}: {html}");
        }
        assert!(!html.contains("<section popover") && !html.contains("data-togi-measure"));
    }

    #[test]
    fn keeps_complete_states_before_a_crash() {
        let script = format!("{OK}process.stdout.write('{{'); process.exit(3)");
        let (states, lost) = run(&script, Duration::from_secs(20));
        assert_eq!(states.len(), 1);
        assert_eq!(states[0].id, "/ok");
        assert_eq!(lost.len(), 1);
        assert_eq!(lost[0].id, "/broken");
        assert_eq!(lost[0].status, "failed");
        assert!(lost[0].note.contains("ended early"), "{}", lost[0].note);
    }

    #[test]
    fn reports_every_missing_state_when_a_worker_stalls() {
        // Nothing needs to run before the deadline, even on a slow CI host.
        let (states, lost) = run("setInterval(() => {}, 1000)", Duration::from_millis(100));
        assert!(states.is_empty());
        assert_eq!(lost.len(), 2);
        for state in lost {
            assert_eq!(state.status, "failed");
            assert!(state.note.contains("did not finish"), "{}", state.note);
        }
    }
}
