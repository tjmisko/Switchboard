use std::path::{Path, PathBuf};

fn rust_files(dir: &Path, found: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            rust_files(&path, found);
        } else if path.extension().is_some_and(|ext| ext == "rs") {
            found.push(path);
        }
    }
}

fn indent(line: &str) -> usize {
    line.len() - line.trim_start().len()
}

fn is_use(line: &str) -> bool {
    let line = line.trim_start();
    let line = match line.strip_prefix("pub") {
        Some(rest) if rest.starts_with('(') => rest.split_once(") ").map_or("", |(_, rest)| rest),
        Some(rest) => rest.trim_start(),
        None => line,
    };
    line.starts_with("use ")
}

fn opens_module(line: &str) -> bool {
    let words: Vec<&str> = line.split_whitespace().collect();
    matches!(words.as_slice(), [.., "mod", _, "{"])
}

// CI checks rustfmt, so the nearest line above with less indent opens the enclosing block.
fn inline_uses(text: &str) -> Vec<usize> {
    let lines: Vec<&str> = text.lines().collect();
    let inline = |at: usize| {
        let depth = indent(lines[at]);
        if depth == 0 || !is_use(lines[at]) {
            return false;
        }
        lines[..at]
            .iter()
            .rev()
            .filter(|line| !line.trim().is_empty())
            .find(|line| indent(line) < depth)
            .is_some_and(|line| !opens_module(line))
    };
    (0..lines.len())
        .filter(|at| inline(*at))
        .map(|at| at + 1)
        .collect()
}

#[test]
fn should_find_no_inline_use_when_scanning_the_crate() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut files = vec![root.join("build.rs")];
    for dir in ["src", "tests", "examples"] {
        rust_files(&root.join(dir), &mut files);
    }
    assert!(files.len() > 100, "scanned only {} files", files.len());
    let mut found = Vec::new();
    for file in files {
        let text = std::fs::read_to_string(&file).unwrap();
        let name = file.strip_prefix(root).unwrap().display().to_string();
        found.extend(
            inline_uses(&text)
                .into_iter()
                .map(|line| format!("{name}:{line}")),
        );
    }
    assert!(
        found.is_empty(),
        "move each `use` to the top of its module: {found:#?}"
    );
}

#[test]
fn should_flag_a_use_when_it_sits_inside_a_function_or_block() {
    for (text, line) in [
        ("fn a() {\n    use std::fs;\n}\n", 2),
        ("fn a() {\n    let b = 1;\n\n    use std::fs;\n}\n", 4),
        ("fn a(\n    b: u8,\n) -> u8 {\n    use std::fs;\n}\n", 4),
        ("fn a() {\n    {\n        use std::fs;\n    }\n}\n", 3),
        (
            "impl A {\n    fn a() {\n        use std::{\n            fs,\n        };\n    }\n}\n",
            3,
        ),
        (
            "mod tests {\n    fn a() {\n        use super::*;\n    }\n}\n",
            3,
        ),
        ("fn a() {\n    #[cfg(unix)]\n    use std::fs;\n}\n", 3),
        ("fn a() {\n    pub(crate) use std::fs;\n}\n", 2),
    ] {
        assert_eq!(inline_uses(text), [line], "{text}");
    }
}

#[test]
fn should_accept_a_use_when_it_sits_at_module_level() {
    for text in [
        "use std::fs;\n",
        "#[cfg(unix)]\nuse std::fs;\n",
        "mod tests {\n    use super::*;\n}\n",
        "pub(crate) mod a {\n    use std::fs;\n\n    #[cfg(unix)]\n    pub use std::io;\n}\n",
        "mod a {\n    mod b {\n        use std::fs;\n    }\n}\n",
        "fn a() -> impl Fn() + use<> {\n    user();\n}\n",
    ] {
        assert_eq!(inline_uses(text), [0; 0], "{text}");
    }
}
