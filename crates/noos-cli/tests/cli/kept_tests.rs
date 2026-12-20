use std::{
    collections::BTreeSet,
    fs,
    path::{Path, PathBuf},
};

use crate::release::{repo, repo_file};

#[derive(Debug, PartialEq)]
enum Token {
    Ident(String),
    Punct(char),
    Str(String),
    Other,
}

struct Lexer {
    chars: Vec<char>,
    at: usize,
}

impl Lexer {
    fn peek(&self, ahead: usize) -> Option<char> {
        self.chars.get(self.at + ahead).copied()
    }

    fn skip_line(&mut self) {
        while self.peek(0).is_some_and(|c| c != '\n') {
            self.at += 1;
        }
    }

    fn skip_block(&mut self) {
        let mut depth = 0;
        while let Some(c) = self.peek(0) {
            if c == '/' && self.peek(1) == Some('*') {
                depth += 1;
                self.at += 2;
            } else if c == '*' && self.peek(1) == Some('/') {
                depth -= 1;
                self.at += 2;
                if depth == 0 {
                    return;
                }
            } else {
                self.at += 1;
            }
        }
    }

    fn quoted(&mut self) -> Token {
        self.at += 1;
        let mut text = String::new();
        while let Some(c) = self.peek(0) {
            self.at += 1;
            match c {
                '"' => break,
                '\\' => {
                    text.extend(self.peek(0));
                    self.at += 1;
                }
                _ => text.push(c),
            }
        }
        Token::Str(text)
    }

    fn raw(&mut self) -> Token {
        let mut hashes = 0;
        while self.peek(0) == Some('#') {
            hashes += 1;
            self.at += 1;
        }
        self.at += 1;
        let mut text = String::new();
        while let Some(c) = self.peek(0) {
            self.at += 1;
            if c == '"' && (0..hashes).all(|k| self.peek(k) == Some('#')) {
                self.at += hashes;
                break;
            }
            text.push(c);
        }
        Token::Str(text)
    }

    fn raw_starts(&self, from: usize) -> bool {
        let mut ahead = from;
        while self.peek(ahead) == Some('#') {
            ahead += 1;
        }
        self.peek(ahead) == Some('"')
    }

    fn quote(&mut self) -> Token {
        if self.peek(1) == Some('\\') {
            self.at += 3;
            while self.peek(0).is_some_and(|c| c != '\'') {
                self.at += 1;
            }
            self.at += 1;
        } else if self.peek(2) == Some('\'') {
            self.at += 3;
        } else {
            self.at += 1;
            self.word();
        }
        Token::Other
    }

    fn word(&mut self) -> String {
        let start = self.at;
        while self
            .peek(0)
            .is_some_and(|c| c.is_alphanumeric() || c == '_')
        {
            self.at += 1;
        }
        self.chars[start..self.at].iter().collect()
    }

    fn prefixed(&mut self, c: char) -> Option<Token> {
        let next = self.peek(1);
        if matches!(c, 'b' | 'c') && next == Some('"') {
            self.at += 1;
            return Some(self.quoted());
        }
        if c == 'b' && next == Some('\'') {
            self.at += 1;
            return Some(self.quote());
        }
        let r = usize::from(c != 'r');
        if (c == 'r' || (matches!(c, 'b' | 'c') && next == Some('r'))) && self.raw_starts(r + 1) {
            self.at += r + 1;
            return Some(self.raw());
        }
        if c == 'r' && next == Some('#') {
            self.at += 2;
            return Some(Token::Ident(self.word()));
        }
        None
    }

    fn next_token(&mut self) -> Option<Token> {
        loop {
            let c = self.peek(0)?;
            if c.is_whitespace() {
                self.at += 1;
            } else if c == '/' && self.peek(1) == Some('/') {
                self.skip_line();
            } else if c == '/' && self.peek(1) == Some('*') {
                self.skip_block();
            } else {
                break;
            }
        }
        let c = self.peek(0)?;
        if let Some(token) = self.prefixed(c) {
            return Some(token);
        }
        Some(match c {
            '"' => self.quoted(),
            '\'' => self.quote(),
            _ if c.is_alphabetic() || c == '_' => Token::Ident(self.word()),
            _ if c.is_ascii_digit() => {
                self.word();
                Token::Other
            }
            _ => {
                self.at += 1;
                Token::Punct(c)
            }
        })
    }
}

fn lex(source: &str) -> Vec<Token> {
    let mut lexer = Lexer {
        chars: source.chars().collect(),
        at: 0,
    };
    std::iter::from_fn(|| lexer.next_token()).collect()
}

#[derive(Default)]
struct Attributes {
    test: bool,
    path: Option<String>,
}

fn attribute_end(tokens: &[Token], open: usize) -> usize {
    let mut depth = 0;
    for (at, token) in tokens.iter().enumerate().skip(open) {
        match token {
            Token::Punct('[') => depth += 1,
            Token::Punct(']') => {
                depth -= 1;
                if depth == 0 {
                    return at;
                }
            }
            _ => {}
        }
    }
    tokens.len()
}

fn read_attribute(inside: &[Token], into: &mut Attributes) {
    let mut at = 0;
    let mut last = None;
    while let Some(Token::Ident(name)) = inside.get(at) {
        last = Some(name.as_str());
        if inside.get(at + 1) == Some(&Token::Punct(':'))
            && inside.get(at + 2) == Some(&Token::Punct(':'))
        {
            at += 3;
        } else {
            at += 1;
            break;
        }
    }
    let ends = matches!(inside.get(at), None | Some(Token::Punct('(')));
    if last == Some("test") && ends {
        into.test = true;
    }
    if let [Token::Ident(name), Token::Punct('='), Token::Str(path)] = inside
        && name == "path"
    {
        into.path = Some(path.clone());
    }
}

struct Module<'a> {
    file: &'a Path,
    path: &'a [String],
    owns_folder: bool,
}

impl Module<'_> {
    fn child_folder(&self, inline: &[String]) -> PathBuf {
        let folder = self.file.parent().expect("a file has a folder");
        let mut base = if self.owns_folder {
            folder.to_path_buf()
        } else {
            let stem = self.file.file_stem().expect("a file has a name");
            folder.join(stem)
        };
        base.extend(inline);
        base
    }

    fn child_file(&self, inline: &[String], name: &str, path: Option<&str>) -> (PathBuf, bool) {
        if let Some(path) = path {
            if inline.is_empty() {
                let folder = self.file.parent().expect("a file has a folder");
                return (folder.join(path), true);
            }
            return (self.child_folder(inline).join(path), true);
        }
        let base = self.child_folder(inline);
        let file = base.join(format!("{name}.rs"));
        if file.is_file() {
            return (file, false);
        }
        (base.join(name).join("mod.rs"), true)
    }

    fn tests(&self, found: &mut BTreeSet<String>) {
        let source = fs::read_to_string(self.file)
            .unwrap_or_else(|e| panic!("read {}: {e}", self.file.display()));
        Walk {
            module: self,
            tokens: lex(&source),
            inline: Vec::new(),
            depth: 0,
            attributes: Attributes::default(),
            found,
        }
        .run();
    }
}

struct Walk<'a> {
    module: &'a Module<'a>,
    tokens: Vec<Token>,
    inline: Vec<(String, usize)>,
    depth: usize,
    attributes: Attributes,
    found: &'a mut BTreeSet<String>,
}

impl Walk<'_> {
    fn inline_names(&self) -> Vec<String> {
        self.inline.iter().map(|(name, _)| name.clone()).collect()
    }

    fn path_to(&self, name: &str) -> Vec<String> {
        let mut path = self.module.path.to_vec();
        path.extend(self.inline_names());
        path.push(name.to_owned());
        path
    }

    fn attribute(&mut self, at: usize) -> Option<usize> {
        let inner = self.tokens.get(at + 1) == Some(&Token::Punct('!'));
        let open = at + 1 + usize::from(inner);
        if self.tokens.get(open) != Some(&Token::Punct('[')) {
            return None;
        }
        let end = attribute_end(&self.tokens, open);
        if !inner {
            read_attribute(
                &self.tokens[open + 1..end.min(self.tokens.len())],
                &mut self.attributes,
            );
        }
        Some(end + 1)
    }

    fn function(&mut self, at: usize) {
        if let Some(Token::Ident(name)) = self.tokens.get(at + 1)
            && self.attributes.test
        {
            let test = self.path_to(name).join("::");
            self.found.insert(test);
        }
    }

    fn module(&mut self, at: usize) -> usize {
        let Some(Token::Ident(name)) = self.tokens.get(at + 1) else {
            return at + 1;
        };
        let name = name.clone();
        match self.tokens.get(at + 2) {
            Some(Token::Punct(';')) => {
                let (file, owns_folder) = self.module.child_file(
                    &self.inline_names(),
                    &name,
                    self.attributes.path.as_deref(),
                );
                Module {
                    file: &file,
                    path: &self.path_to(&name),
                    owns_folder,
                }
                .tests(self.found);
                at + 3
            }
            Some(Token::Punct('{')) => {
                self.depth += 1;
                self.inline.push((name, self.depth));
                at + 3
            }
            _ => at + 1,
        }
    }

    fn step(&mut self, at: usize) -> usize {
        match &self.tokens[at] {
            Token::Punct('#') => {
                if let Some(next) = self.attribute(at) {
                    return next;
                }
            }
            Token::Punct('{') => self.depth += 1,
            Token::Punct('}') => {
                if self
                    .inline
                    .last()
                    .is_some_and(|(_, opened)| *opened == self.depth)
                {
                    self.inline.pop();
                }
                self.depth -= 1;
            }
            Token::Ident(word) if word == "fn" => self.function(at),
            Token::Ident(word) if word == "mod" => {
                let next = self.module(at);
                self.attributes = Attributes::default();
                return next;
            }
            Token::Punct(';') => {}
            _ => return at + 1,
        }
        self.attributes = Attributes::default();
        at + 1
    }

    fn run(&mut self) {
        let mut at = 0;
        while at < self.tokens.len() {
            at = self.step(at);
        }
    }
}

fn target_roots(krate: &Path) -> Vec<PathBuf> {
    let mut roots: Vec<PathBuf> = ["src/lib.rs", "src/main.rs"]
        .iter()
        .map(|root| krate.join(root))
        .collect();
    for folder in ["src/bin", "tests"] {
        let Ok(entries) = fs::read_dir(krate.join(folder)) else {
            continue;
        };
        for entry in entries {
            let path = entry.expect("read a folder entry").path();
            if path.is_dir() {
                roots.push(path.join("main.rs"));
            } else if path.extension().is_some_and(|ext| ext == "rs") {
                roots.push(path);
            }
        }
    }
    roots.retain(|root| root.is_file());
    roots
}

fn shown(path: &Path) -> String {
    let relative = path.strip_prefix(repo()).expect("a path in the repository");
    let parts: Vec<String> = relative
        .components()
        .map(|part| part.as_os_str().to_string_lossy().into_owned())
        .collect();
    parts.join("/")
}

fn tests_in_crates() -> BTreeSet<String> {
    let mut all = BTreeSet::new();
    for entry in fs::read_dir(repo().join("crates")).expect("read crates/") {
        let krate = entry.expect("read a folder entry").path();
        for root in target_roots(&krate) {
            let mut found = BTreeSet::new();
            Module {
                file: &root,
                path: &[],
                owns_folder: true,
            }
            .tests(&mut found);
            let target = shown(&root);
            all.extend(found.into_iter().map(|test| format!("{target} {test}")));
        }
    }
    all
}

#[test]
fn every_test_on_main_still_exists_under_the_same_name() {
    let on_main = repo_file("crates/noos-cli/tests/cli/tests-on-main.txt");
    let on_main: Vec<&str> = on_main.lines().collect();
    assert!(
        on_main.len() > 1000,
        "tests-on-main.txt lists main's tests: {} lines",
        on_main.len()
    );
    let now = tests_in_crates();
    let missing: Vec<&str> = on_main
        .into_iter()
        .filter(|test| !now.contains(*test))
        .collect();
    assert!(
        missing.is_empty(),
        "each test on main is still a #[test] or #[tokio::test] fn, in the same target and \
         module, with the same name; missing:\n{}",
        missing.join("\n")
    );
}
