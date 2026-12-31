//! Finds the directories a shell command moves to, without running it.

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
};

const MAX_DIRS: usize = 64;
const MAX_DEPTH: usize = 3;
const PREFIXES: [&str; 11] = [
    "if", "then", "elif", "else", "while", "until", "do", "!", "{", "time", "command",
];
const SHELLS: [&str; 4] = ["sh", "bash", "zsh", "dash"];

pub struct Context<'a> {
    pub base: Option<&'a Path>,
    pub home: Option<&'a Path>,
    pub env: &'a dyn Fn(&str) -> Option<String>,
    pub is_dir: &'a dyn Fn(&Path) -> bool,
}

// A target that is missing or that the text does not show makes the directory unknown,
// so relative targets after it are skipped too.
pub fn shell_dirs(command: &str, context: &Context) -> Vec<PathBuf> {
    let mut walk = Walk {
        context,
        dirs: Vec::new(),
        here: Here {
            dir: context.base.map(Path::to_path_buf),
            previous: None,
            vars: HashMap::new(),
        },
        depth: 0,
    };
    walk.run(command);
    walk.dirs
}

#[derive(Clone)]
struct Here {
    dir: Option<PathBuf>,
    previous: Option<PathBuf>,
    // None: assigned, but not to something the text shows.
    vars: HashMap<String, Option<String>>,
}

#[derive(Default)]
struct Word {
    text: String,
    started: bool,
    unknown: bool,
}

impl Word {
    fn known(&self) -> Option<&str> {
        (!self.unknown).then_some(self.text.as_str())
    }

    fn push(&mut self, c: char) {
        self.started = true;
        self.text.push(c);
    }

    fn assignment(&self) -> Option<(&str, Option<&str>)> {
        let (name, value) = self.text.split_once('=')?;
        is_name(name).then_some((name, (!self.unknown).then_some(value)))
    }
}

fn is_name(name: &str) -> bool {
    name.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

struct Walk<'a> {
    context: &'a Context<'a>,
    dirs: Vec<PathBuf>,
    here: Here,
    depth: usize,
}

type Chars<'a> = std::iter::Peekable<std::str::Chars<'a>>;

impl Walk<'_> {
    fn run(&mut self, command: &str) {
        let mut chars = command.chars().peekable();
        let mut words: Vec<Word> = Vec::new();
        let mut word = Word::default();
        let mut subshells = Vec::new();
        let mut heredocs: Vec<(String, bool)> = Vec::new();
        while let Some(c) = chars.next() {
            match c {
                ' ' | '\t' | '\r' => finish(&mut words, &mut word),
                '\n' => {
                    self.segment(&mut words, &mut word);
                    for (end, tabs) in heredocs.drain(..) {
                        skip_heredoc(&mut chars, &end, tabs);
                    }
                }
                ';' | '|' => self.segment(&mut words, &mut word),
                '&' if chars.peek() == Some(&'>') => finish(&mut words, &mut word),
                '&' => self.segment(&mut words, &mut word),
                '(' => {
                    self.segment(&mut words, &mut word);
                    subshells.push(self.here.clone());
                }
                ')' => {
                    self.segment(&mut words, &mut word);
                    if let Some(here) = subshells.pop() {
                        self.here = here;
                    }
                }
                '<' | '>' => {
                    if !word.text.is_empty() && word.text.chars().all(|c| c.is_ascii_digit()) {
                        word = Word::default();
                    }
                    finish(&mut words, &mut word);
                    if let Some(heredoc) = self.redirect(c, &mut chars) {
                        heredocs.push(heredoc);
                    }
                }
                '#' if !word.started => while chars.next_if(|c| *c != '\n').is_some() {},
                _ => self.character(c, &mut chars, &mut word),
            }
        }
        self.segment(&mut words, &mut word);
    }

    fn character(&self, c: char, chars: &mut Chars, word: &mut Word) {
        match c {
            '\\' => match chars.next() {
                Some('\n') | None => {}
                Some(c) => word.push(c),
            },
            '\'' => {
                word.started = true;
                while let Some(c) = chars.next().filter(|c| *c != '\'') {
                    word.push(c);
                }
            }
            '"' => {
                word.started = true;
                while let Some(c) = chars.next().filter(|c| *c != '"') {
                    match c {
                        '\\' => match chars.next() {
                            Some('\n') | None => {}
                            Some(c @ ('"' | '\\' | '$' | '`')) => word.push(c),
                            Some(c) => {
                                word.push('\\');
                                word.push(c);
                            }
                        },
                        '$' | '`' => self.expand(c, chars, word),
                        c => word.push(c),
                    }
                }
            }
            '$' | '`' => self.expand(c, chars, word),
            '~' if !word.started || word.assignment().is_some_and(|(_, v)| v == Some("")) => {
                let ends = chars
                    .peek()
                    .is_none_or(|c| *c == '/' || c.is_whitespace() || ";&|)<>".contains(*c));
                match self.context.home.and_then(Path::to_str).filter(|_| ends) {
                    Some(home) => word.text.push_str(home),
                    None => word.unknown = true,
                }
                word.started = true;
            }
            '*' | '?' | '[' => {
                word.unknown = true;
                word.push(c);
            }
            c => word.push(c),
        }
    }

    fn expand(&self, c: char, chars: &mut Chars, word: &mut Word) {
        word.started = true;
        if c == '`' {
            word.unknown = true;
            while chars.next().is_some_and(|c| c != '`') {}
            return;
        }
        let name = match chars.peek() {
            Some('(') => {
                word.unknown = true;
                chars.next();
                return skip_nested(chars, '(', ')');
            }
            Some('{') => {
                chars.next();
                let mut name = String::new();
                while let Some(c) = chars.next_if(|c| c.is_ascii_alphanumeric() || *c == '_') {
                    name.push(c);
                }
                if chars.next_if_eq(&'}').is_none() {
                    word.unknown = true;
                    return skip_nested(chars, '{', '}');
                }
                name
            }
            _ => {
                let mut name = String::new();
                while let Some(c) = chars.next_if(|c| c.is_ascii_alphanumeric() || *c == '_') {
                    name.push(c);
                }
                name
            }
        };
        match self.variable(&name) {
            Some(value) => word.text.push_str(&value),
            None => word.unknown = true,
        }
    }

    fn variable(&self, name: &str) -> Option<String> {
        if let Some(value) = self.here.vars.get(name) {
            return value.clone();
        }
        let path = |path: Option<&Path>| Some(path?.to_str()?.to_owned());
        match name {
            "PWD" => path(self.here.dir.as_deref()),
            "OLDPWD" => path(self.here.previous.as_deref()),
            "HOME" => path(self.context.home),
            _ if is_name(name) => (self.context.env)(name),
            _ => None,
        }
    }

    // Skips the target of a redirection, or returns the end mark of a heredoc.
    fn redirect(&self, c: char, chars: &mut Chars) -> Option<(String, bool)> {
        let mut heredoc = false;
        if c == '<' && chars.next_if_eq(&'<').is_some() {
            heredoc = chars.next_if_eq(&'<').is_none();
        } else if c == '>' {
            chars.next_if(|c| matches!(c, '>' | '|'));
        }
        let tabs = heredoc && chars.next_if_eq(&'-').is_some();
        chars.next_if_eq(&'&');
        if chars.next_if_eq(&'(').is_some() {
            skip_nested(chars, '(', ')');
            return None;
        }
        while chars.next_if(|c| matches!(c, ' ' | '\t')).is_some() {}
        let mut target = Word::default();
        while let Some(c) = chars.next_if(|c| !c.is_whitespace() && !";&|()<>".contains(*c)) {
            self.character(c, chars, &mut target);
        }
        (heredoc && !target.text.is_empty()).then_some((target.text, tabs))
    }

    fn segment(&mut self, words: &mut Vec<Word>, word: &mut Word) {
        finish(words, word);
        let words = std::mem::take(words);
        let mut words = words.as_slice();
        while let [first, rest @ ..] = words
            && first.known().is_some_and(|w| PREFIXES.contains(&w))
        {
            words = rest;
        }
        let assigned = words.iter().take_while(|w| w.assignment().is_some());
        let assigned = assigned.count();
        if assigned == words.len() {
            return self.assign(words);
        }
        let [name, args @ ..] = &words[assigned..] else {
            return;
        };
        match name.known() {
            Some("export" | "local" | "declare" | "readonly") => self.assign(args),
            Some("for") => {
                if let Some(name) = args.first().and_then(Word::known) {
                    self.here.vars.insert(name.to_owned(), None);
                }
            }
            Some("cd" | "pushd") => self.cd(args),
            Some("popd") => self.here.dir = None,
            Some("git") => self.git(args),
            Some(name) if SHELLS.contains(&name.rsplit('/').next().unwrap_or(name)) => {
                self.shell(args);
            }
            _ => {}
        }
    }

    fn assign(&mut self, words: &[Word]) {
        for (name, value) in words.iter().filter_map(Word::assignment) {
            self.here
                .vars
                .insert(name.to_owned(), value.map(str::to_owned));
        }
    }

    fn cd(&mut self, args: &[Word]) {
        let target = args
            .iter()
            .find(|w| !matches!(w.known(), Some("-P" | "-L" | "-e" | "--")));
        let next = match target {
            None => self.context.home.map(Path::to_path_buf),
            Some(word) => match word.known() {
                Some("-") => self.here.previous.clone(),
                Some(path) => self.resolve(self.here.dir.as_deref(), path),
                None => None,
            },
        };
        self.here.previous = std::mem::replace(&mut self.here.dir, next.clone());
        self.found(next);
    }

    fn git(&mut self, args: &[Word]) {
        let mut dir = self.here.dir.clone();
        let mut named = false;
        let mut args = args.iter();
        while let Some(word) = args.next() {
            match word.known() {
                Some("-C") => {
                    let path = args.next().and_then(Word::known);
                    dir = path.and_then(|path| self.resolve(dir.as_deref(), path));
                    named = true;
                }
                Some("-c") => {
                    args.next();
                }
                Some(option) if option.starts_with('-') => {}
                _ => break,
            }
        }
        if named {
            self.found(dir);
        }
    }

    fn shell(&mut self, args: &[Word]) {
        let script = args
            .iter()
            .position(|w| {
                w.known()
                    .is_some_and(|w| w.starts_with('-') && !w.starts_with("--") && w.ends_with('c'))
            })
            .and_then(|at| args.get(at + 1)?.known());
        let Some(script) = script.filter(|_| self.depth < MAX_DEPTH) else {
            return;
        };
        let here = self.here.clone();
        self.depth += 1;
        self.run(script);
        self.depth -= 1;
        self.here = here;
    }

    fn resolve(&self, base: Option<&Path>, path: &str) -> Option<PathBuf> {
        if path.is_empty() {
            return None;
        }
        let path = Path::new(path);
        // On Windows /a has a root but is not absolute.
        let path = if path.has_root() {
            path.to_path_buf()
        } else {
            base?.join(path)
        };
        (self.context.is_dir)(&path).then_some(path)
    }

    fn found(&mut self, dir: Option<PathBuf>) {
        if let Some(dir) = dir
            && self.dirs.len() < MAX_DIRS
            && !self.dirs.contains(&dir)
        {
            self.dirs.push(dir);
        }
    }
}

fn finish(words: &mut Vec<Word>, word: &mut Word) {
    if word.started {
        words.push(std::mem::take(word));
    }
}

fn skip_nested(chars: &mut Chars, open: char, close: char) {
    let mut depth = 1;
    while let Some(c) = chars.next() {
        match c {
            '\\' => {
                chars.next();
            }
            '\'' => while chars.next().is_some_and(|c| c != '\'') {},
            c if c == open => depth += 1,
            c if c == close => {
                depth -= 1;
                if depth == 0 {
                    return;
                }
            }
            _ => {}
        }
    }
}

fn skip_heredoc(chars: &mut Chars, end: &str, tabs: bool) {
    while chars.peek().is_some() {
        let line: String = chars.by_ref().take_while(|c| *c != '\n').collect();
        let line = if tabs {
            line.trim_start_matches('\t')
        } else {
            &line
        };
        if line == end {
            return;
        }
    }
}
