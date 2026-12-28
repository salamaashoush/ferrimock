//! Keeps the documentation true: every YAML sample in the site, the README and
//! on the landing page has to load, and every `ferrimock` command has to parse.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::string_slice
)]

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use clap::{Arg, CommandFactory};
use regex::Regex;

struct Sample {
    /// `file:line`, to find it again.
    at: String,
    language: String,
    text: String,
}

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn files_below(directory: &Path, extensions: &[&str], out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(directory).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            files_below(&path, extensions, out);
        } else if path
            .extension()
            .is_some_and(|e| extensions.iter().any(|wanted| e == *wanted))
        {
            out.push(path);
        }
    }
}

fn line_of(text: &str, offset: usize) -> usize {
    text[..offset].matches('\n').count() + 1
}

fn pages() -> Vec<PathBuf> {
    let mut pages = vec![root().join("README.md")];
    files_below(&root().join("site/docs"), &["md", "mdx"], &mut pages);
    files_below(&root().join("skills"), &["md"], &mut pages);
    pages.retain(|p| !p.ends_with("changelog.md"));
    pages
}

fn samples() -> Vec<Sample> {
    let fence = Regex::new(r"(?ms)^```(\w+)[^\n]*\n(.*?)^```").unwrap();
    let mut out = Vec::new();
    for page in pages() {
        let text = std::fs::read_to_string(&page).unwrap();
        for found in fence.captures_iter(&text) {
            out.push(Sample {
                at: format!(
                    "{}:{}",
                    page.display(),
                    line_of(&text, found.get(0).unwrap().start())
                ),
                language: found[1].to_string(),
                text: found[2].to_string(),
            });
        }
    }
    out
}

/// Template literals of the landing page.
fn landing_samples() -> Vec<Sample> {
    let literal = Regex::new(r"(?s)`((?:[^`\\]|\\.)*)`").unwrap();
    let escape = Regex::new(r"\\(.)").unwrap();
    let mut files = Vec::new();
    files_below(
        &root().join("site/theme"),
        &["ts", "tsx", "mjs"],
        &mut files,
    );
    let mut out = Vec::new();
    for file in files {
        let text = std::fs::read_to_string(&file).unwrap();
        // One with a hole in it is no whole sample.
        let whole = |found: &regex::Captures<'_>| !found[1].contains("${");
        for found in literal.captures_iter(&text).filter(whole) {
            out.push(Sample {
                at: format!(
                    "{}:{}",
                    file.display(),
                    line_of(&text, found.get(0).unwrap().start())
                ),
                language: String::new(),
                text: escape
                    .replace_all(&found[1], |c: &regex::Captures<'_>| match &c[1] {
                        "n" => "\n".to_string(),
                        other => other.to_string(),
                    })
                    .into_owned(),
            });
        }
    }
    out
}

/// The sample as a collection file, if that is what it shows. Samples of
/// something else, such as a CI workflow, and single keys of a mock are not.
fn collection(text: &str) -> Option<String> {
    let top = text
        .lines()
        .find(|l| !l.trim().is_empty() && !l.trim_start().starts_with('#'))?;
    if top.starts_with("- id:") {
        let indented: Vec<String> = text.lines().map(|l| format!("  {l}")).collect();
        return Some(format!("mocks:\n{}\n", indented.join("\n")));
    }
    let keys = [
        "mocks:",
        "machines:",
        "invariants:",
        "world:",
        "conformance:",
    ];
    text.lines()
        .any(|l| keys.iter().any(|k| l.starts_with(k)))
        .then(|| text.to_string())
}

fn ferrimock(args: &[&str], directory: &Path) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_ferrimock"))
        .args(args)
        .current_dir(directory)
        .stdin(Stdio::null())
        .output()
        .unwrap()
}

#[test]
fn every_yaml_sample_loads() {
    let directory = tempfile::tempdir().unwrap();
    let fixtures = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/docs");
    for entry in std::fs::read_dir(fixtures).unwrap() {
        let path = entry.unwrap().path();
        // The landing page keeps its documents in `specs/`.
        for place in ["", "specs"] {
            let target = directory.path().join(place);
            std::fs::create_dir_all(&target).unwrap();
            std::fs::copy(&path, target.join(path.file_name().unwrap())).unwrap();
        }
    }
    // The documents of the playground stand beside its mock files.
    let examples = std::fs::read_to_string(root().join("site/theme/live/examples.mjs")).unwrap();
    let document = Regex::new(r"(?s)'([\w.]+\.(?:yaml|graphql))': `([^`]*)`").unwrap();
    for found in document.captures_iter(&examples) {
        std::fs::write(directory.path().join(&found[1]), &found[2]).unwrap();
    }
    // What the page on files serves.
    for file in ["media/intro.mp4", "dist/index.html"] {
        let file = directory.path().join(file);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, "").unwrap();
    }
    let shown = samples()
        .into_iter()
        .filter(|s| matches!(s.language.as_str(), "yaml" | "yml"))
        .chain(landing_samples());
    let mut broken = Vec::new();
    let mut checked = 0;
    for sample in shown {
        let Some(text) = collection(&sample.text) else {
            continue;
        };
        checked += 1;
        std::fs::write(directory.path().join("sample.yaml"), text).unwrap();
        let output = ferrimock(&["check", "sample.yaml", "-f", "json"], directory.path());
        // What a sample breaks on purpose is reported under other codes.
        let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap_or_default();
        let loads = report["findings"].as_array().is_some_and(|all| {
            all.iter()
                .all(|f| !["E002", "V007", "V008"].contains(&f["code"].as_str().unwrap_or("")))
        });
        if !loads {
            broken.push(format!(
                "{}\n{}{}",
                sample.at,
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            ));
        }
    }
    assert!(broken.is_empty(), "{}", broken.join("\n\n"));
    assert!(checked >= 45, "only {checked} samples were found");
}

#[test]
fn every_command_exists() {
    let quoted = Regex::new(r"'(ferrimock [a-z][^'\n]*)'").unwrap();
    let mut commands: Vec<(String, String)> = Vec::new();
    for sample in samples() {
        if !matches!(sample.language.as_str(), "bash" | "sh" | "shell") {
            continue;
        }
        for line in sample.text.replace("\\\n", " ").lines() {
            if line.trim_start().starts_with("ferrimock ") {
                commands.push((sample.at.clone(), line.trim().to_string()));
            }
        }
    }
    let mut files = Vec::new();
    files_below(
        &root().join("site/theme"),
        &["ts", "tsx", "mjs"],
        &mut files,
    );
    for file in files {
        let text = std::fs::read_to_string(&file).unwrap();
        for found in quoted.captures_iter(&text) {
            let at = format!(
                "{}:{}",
                file.display(),
                line_of(&text, found.get(0).unwrap().start())
            );
            commands.push((at, found[1].to_string()));
        }
    }
    let ends = Regex::new(r"\s(?:#|\||<|>|&&|&)(?:\s|$)").unwrap();
    let directory = tempfile::tempdir().unwrap();
    let mut broken = Vec::new();
    for (at, line) in &commands {
        let line = ends.split(line).next().unwrap();
        let words = ferrimock_cli::ops::check::split_stdio_command(line).unwrap();
        let mut args: Vec<&str> = words.1.iter().map(String::as_str).collect();
        if args == ["--version"] {
            continue;
        }
        // clap reports the first thing it does not know, so getting as far as
        // this flag means that everything before it exists. Nothing runs.
        args.push("--no-such-flag");
        let output = ferrimock(&args, directory.path());
        let error = String::from_utf8_lossy(&output.stderr);
        if !error
            .lines()
            .next()
            .unwrap_or("")
            .contains("--no-such-flag")
        {
            broken.push(format!(
                "{at}: {line}\n  {}",
                error.lines().next().unwrap_or("")
            ));
        }
    }
    assert!(broken.is_empty(), "{}", broken.join("\n"));
    assert!(
        commands.len() >= 90,
        "only {} commands were found",
        commands.len()
    );
}

#[test]
fn every_link_leads_to_a_page() {
    let link = Regex::new(r"\]\((/[a-z][\w/-]*)(?:#[\w-]*)?\)").unwrap();
    let docs = root().join("site/docs");
    let mut broken = Vec::new();
    for source in pages() {
        let text = std::fs::read_to_string(&source).unwrap();
        for found in link.captures_iter(&text) {
            let target = &found[1][1..];
            // The site copies these two from the root of the repository.
            let page = match target {
                "changelog" => root().join("CHANGELOG.md"),
                "upgrading" => root().join("UPGRADING.md"),
                _ => docs.join(format!("{target}.md")),
            };
            if !page.exists() && !page.with_extension("mdx").exists() {
                broken.push(format!("{}: {}", source.display(), &found[1]));
            }
        }
    }
    assert!(broken.is_empty(), "{broken:#?}");
}

/// Help text as Markdown, where `<` would start a tag.
fn cell(text: &str) -> String {
    let parts: Vec<String> = text
        .split('`')
        .enumerate()
        .map(|(i, part)| {
            let part = part.replace('|', "\\|");
            if i % 2 == 0 {
                part.replace('<', "&lt;").replace('{', "&#123;")
            } else {
                part
            }
        })
        .collect();
    parts.join("`")
}

fn row(argument: &Arg) -> String {
    let values: Vec<&str> = argument
        .get_value_names()
        .unwrap_or_default()
        .iter()
        .map(clap::builder::Str::as_str)
        .collect();
    let mut name = if argument.is_positional() {
        let name = values.join(" ");
        if argument.is_required_set() {
            format!("<{name}>")
        } else {
            format!("[{name}]")
        }
    } else {
        let long = argument.get_long().unwrap();
        match argument.get_short() {
            Some(short) => format!("-{short}, --{long}"),
            None => format!("--{long}"),
        }
    };
    if !argument.is_positional() && argument.get_action().takes_values() {
        name = format!("{name} <{}>", values.join(" "));
    }
    let stated = Regex::new(r"\[default: ([^\]]+)\]").unwrap();
    let help = argument.get_help().unwrap().to_string();
    let mut help = cell(&stated.replace(&help, "(default: $1)"));
    // Of a yes-or-no flag, clap has these as well.
    if argument.get_action().takes_values() {
        let possible: Vec<String> = argument
            .get_possible_values()
            .iter()
            .filter(|v| !v.is_hide_set())
            .map(|v| format!("`{}`", v.get_name()))
            .collect();
        if !possible.is_empty() {
            help = format!("{help}: {}", possible.join(", "));
        }
        if let [default] = argument.get_default_values() {
            help = format!("{help} (default: `{}`)", default.to_string_lossy());
        }
    }
    format!("| `{name}` | {help} |\n")
}

/// Editors fetch the schema from the site. `UPDATE_DOCS=1` writes it.
#[test]
fn the_published_schema_is_the_one_the_binary_has() {
    let file = root().join("site/docs/public/mock.schema.json");
    let output = ferrimock(&["schema"], &root());
    let wanted = String::from_utf8(output.stdout).unwrap();
    if std::env::var_os("UPDATE_DOCS").is_some() {
        std::fs::write(&file, &wanted).unwrap();
        return;
    }
    assert!(
        std::fs::read_to_string(&file).is_ok_and(|text| text == wanted),
        "run `UPDATE_DOCS=1 cargo test -p ferrimock-cli --test docs`"
    );
}

/// The generators page lists what `fake list` does, and every function on it
/// renders. `UPDATE_DOCS=1` writes it.
#[test]
fn the_generators_page_lists_the_generators_there_are() {
    use std::fmt::Write as _;
    let page = root().join("site/docs/concepts/generators.md");
    let text = std::fs::read_to_string(&page).unwrap();
    let mut wanted = text.split("## Generators\n").next().unwrap().to_string();
    wanted.push_str("## Generators\n");
    let mut all = ferrimock_cli::ops::fake::list_generators(None, None);
    all.retain(|g| !matches!(g.category.as_str(), "image" | "pdf" | "file"));
    all.sort_by(|a, b| a.category.cmp(&b.category));
    let mut category = String::new();
    let request = ferrimock::types::RequestContext::new();
    for generator in all {
        if generator.category != category {
            category.clone_from(&generator.category);
            let title = category[..1].to_uppercase() + &category[1..];
            write!(
                wanted,
                "\n### {title}\n\n| Name | Function | What | Example |\n|---|---|---|---|\n"
            )
            .unwrap();
        }
        let full = format!("fake_{}", generator.name);
        let known = ferrimock::template::fake_data::generator(&full);
        let call = known.map_or_else(|| format!("{}()", generator.name), |_| full + "()");
        let renders =
            ferrimock::template::render_template(&format!("{{{{ {call} }}}}"), &request).is_ok();
        let function = if renders {
            format!("`{call}`")
        } else {
            "command only".into()
        };
        writeln!(
            wanted,
            "| `{}` | {function} | {} | `{}` |",
            generator.name,
            cell(&generator.description),
            generator.example
        )
        .unwrap();
    }
    if std::env::var_os("UPDATE_DOCS").is_some() {
        std::fs::write(&page, &wanted).unwrap();
        return;
    }
    assert!(
        wanted == text,
        "run `UPDATE_DOCS=1 cargo test -p ferrimock-cli --test docs`"
    );
}

/// The options in the CLI reference are those of the binary. Run with
/// `UPDATE_DOCS=1` to write them after changing a flag.
#[test]
fn the_reference_lists_the_options_there_are() {
    let page = root().join("site/docs/cli/reference.md");
    let text = std::fs::read_to_string(&page).unwrap();
    let mut cli = ferrimock_cli::cli::Cli::command();
    cli.build();

    let mut sections: Vec<(String, String)> = Vec::new();
    let table = |arguments: Vec<&Arg>| -> String {
        arguments
            .into_iter()
            .filter(|a| !matches!(a.get_id().as_str(), "help" | "version"))
            .map(row)
            .collect()
    };
    sections.push((
        "## Options of every command".into(),
        table(cli.get_arguments().collect()),
    ));
    let mut pending: Vec<(String, &clap::Command)> = vec![("ferrimock".into(), &cli)];
    while let Some((words, command)) = pending.pop() {
        for sub in command.get_subcommands().filter(|s| s.get_name() != "help") {
            let words = format!("{words} {}", sub.get_name());
            let (report, own): (Vec<&Arg>, Vec<&Arg>) = sub
                .get_arguments()
                .filter(|a| !a.is_global_set())
                .partition(|a| a.get_help_heading() == Some("Report"));
            if words == "ferrimock check" {
                sections.push(("### Report options".into(), table(report)));
            }
            if !sub.is_subcommand_required_set() {
                sections.push((format!("### `{words}`"), table(own)));
            }
            pending.push((words, sub));
        }
    }

    let mut wanted = text.clone();
    for (heading, rows) in &sections {
        let start = wanted
            .find(&format!("{heading}\n"))
            .unwrap_or_else(|| panic!("no section {heading}"));
        if rows.is_empty() {
            continue;
        }
        let body = start + heading.len();
        let end = wanted[body..]
            .find("\n## ")
            .map_or(wanted.len(), |i| body + i);
        let end = wanted[body..end].find("\n### ").map_or(end, |i| body + i);
        let from = body
            + wanted[body..end]
                .find("|---|---|\n")
                .unwrap_or_else(|| panic!("no table below {heading}"))
            + "|---|---|\n".len();
        let to = from
            + wanted[from..end]
                .split_inclusive('\n')
                .take_while(|l| l.starts_with('|'))
                .map(str::len)
                .sum::<usize>();
        wanted.replace_range(from..to, rows);
    }
    let headings = Regex::new(r"(?m)^### `.*`$").unwrap();
    for found in headings.find_iter(&text) {
        assert!(
            sections.iter().any(|(h, _)| h == found.as_str()),
            "{} is not a command",
            found.as_str()
        );
    }
    if std::env::var_os("UPDATE_DOCS").is_some() {
        std::fs::write(&page, &wanted).unwrap();
        return;
    }
    assert!(
        wanted == text,
        "run `UPDATE_DOCS=1 cargo test -p ferrimock-cli --test docs`"
    );
}
