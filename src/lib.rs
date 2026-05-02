use std::collections::{HashMap, HashSet};
use std::env;
use std::fs;
use std::path::{Path, PathBuf};

use globset::{GlobBuilder, GlobSet, GlobSetBuilder};
use regex::Regex;
use yaml_rust2::parser::{Event, Parser};
use yaml_rust2::scanner::{Scanner, TScalarStyle, Token, TokenType};
use yaml_rust2::{Yaml, YamlLoader};

const DEFAULT_CONF: &str = include_str!("../yamllint/conf/default.yaml");
const RELAXED_CONF: &str = include_str!("../yamllint/conf/relaxed.yaml");

const RULE_IDS: &[&str] = &[
    "anchors",
    "braces",
    "brackets",
    "colons",
    "commas",
    "comments",
    "comments-indentation",
    "document-end",
    "document-start",
    "empty-lines",
    "empty-values",
    "float-values",
    "hyphens",
    "indentation",
    "key-duplicates",
    "key-ordering",
    "line-length",
    "new-line-at-end-of-file",
    "new-lines",
    "octal-values",
    "quoted-strings",
    "trailing-spaces",
    "truthy",
];

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Level {
    Warning,
    Error,
}

impl Level {
    pub fn score(self) -> u8 {
        match self {
            Self::Warning => 1,
            Self::Error => 2,
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            Self::Warning => "warning",
            Self::Error => "error",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Format {
    Parsable,
    Standard,
    Colored,
    Github,
    Auto,
}

impl Format {
    pub fn resolve(self) -> Self {
        if self != Self::Auto {
            return self;
        }
        if env::var_os("GITHUB_ACTIONS").is_some() && env::var_os("GITHUB_WORKFLOW").is_some() {
            Self::Github
        } else {
            Self::Standard
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Problem {
    pub line: usize,
    pub column: usize,
    pub desc: String,
    pub rule: Option<String>,
    pub level: Level,
}

impl Problem {
    fn new(
        line: usize,
        column: usize,
        desc: impl Into<String>,
        rule: impl Into<Option<String>>,
        level: Level,
    ) -> Self {
        Self {
            line: line.max(1),
            column: column.max(1),
            desc: desc.into(),
            rule: rule.into(),
            level,
        }
    }

    fn message(&self) -> String {
        match &self.rule {
            Some(rule) => format!("{} ({rule})", self.desc),
            None => self.desc.clone(),
        }
    }

    pub fn format_parsable(&self, filename: &str) -> String {
        format!(
            "{filename}:{}:{}: [{}] {}",
            self.line,
            self.column,
            self.level.as_str(),
            self.message()
        )
    }

    pub fn format_standard(&self) -> String {
        let mut line = format!("  {}:{}", self.line, self.column);
        while line.len() < 12 {
            line.push(' ');
        }
        line.push_str(self.level.as_str());
        while line.len() < 21 {
            line.push(' ');
        }
        line.push_str(&self.desc);
        if let Some(rule) = &self.rule {
            line.push_str(&format!("  ({rule})"));
        }
        line
    }

    pub fn format_standard_color(&self) -> String {
        let mut line = format!("  \x1b[2m{}:{}\x1b[0m", self.line, self.column);
        while line.len() < 20 {
            line.push(' ');
        }
        let color = if self.level == Level::Warning {
            "33"
        } else {
            "31"
        };
        line.push_str(&format!("\x1b[{color}m{}\x1b[0m", self.level.as_str()));
        while line.len() < 38 {
            line.push(' ');
        }
        line.push_str(&self.desc);
        if let Some(rule) = &self.rule {
            line.push_str(&format!("  \x1b[2m({rule})\x1b[0m"));
        }
        line
    }

    pub fn format_github(&self, filename: &str) -> String {
        let mut line = format!(
            "::{} file={filename},line={},col={}::{}:{} ",
            self.level.as_str(),
            self.line,
            self.column,
            self.line,
            self.column
        );
        if let Some(rule) = &self.rule {
            line.push_str(&format!("[{rule}] "));
        }
        line.push_str(&self.desc);
        line
    }
}

#[derive(Clone, Debug)]
enum Opt {
    Bool(bool),
    Int(i64),
    Str(String),
    List(Vec<String>),
}

#[derive(Clone, Debug)]
struct RuleConfig {
    enabled: bool,
    level: Level,
    options: HashMap<String, Opt>,
    ignore: Option<GlobSet>,
}

impl RuleConfig {
    fn opt_bool(&self, key: &str, default: bool) -> bool {
        match self.options.get(key) {
            Some(Opt::Bool(v)) => *v,
            _ => default,
        }
    }

    fn opt_int(&self, key: &str, default: i64) -> i64 {
        match self.options.get(key) {
            Some(Opt::Int(v)) => *v,
            _ => default,
        }
    }

    fn opt_str<'a>(&'a self, key: &str, default: &'a str) -> &'a str {
        match self.options.get(key) {
            Some(Opt::Str(v)) => v,
            _ => default,
        }
    }

    fn opt_list(&self, key: &str) -> Vec<String> {
        match self.options.get(key) {
            Some(Opt::List(v)) => v.clone(),
            _ => Vec::new(),
        }
    }
}

#[derive(Clone, Debug)]
pub struct Config {
    rules: HashMap<String, RuleConfig>,
    yaml_files: GlobSet,
    ignore: Option<GlobSet>,
    pub locale: Option<String>,
}

impl Config {
    fn empty() -> Result<Self, String> {
        let yaml_files = compile_patterns(&["*.yaml".into(), "*.yml".into(), ".yamllint".into()])?;
        let mut rules = HashMap::new();
        for id in RULE_IDS {
            rules.insert((*id).to_string(), default_rule_config(id, false));
        }
        Ok(Self {
            rules,
            yaml_files,
            ignore: None,
            locale: None,
        })
    }

    pub fn default_config() -> Result<Self, String> {
        Self::from_source(DEFAULT_CONF, None)
    }

    pub fn from_file(path: &Path) -> Result<Self, String> {
        let bytes = fs::read(path).map_err(|e| format!("invalid config: {e}"))?;
        let content = decode_bytes(&bytes).map_err(|e| format!("invalid config: {e}"))?;
        Self::from_source(&content, path.parent())
    }

    pub fn from_source(source: &str, base_dir: Option<&Path>) -> Result<Self, String> {
        let docs = YamlLoader::load_from_str(source).map_err(|e| format!("invalid config: {e}"))?;
        let conf = docs
            .first()
            .ok_or_else(|| "invalid config: not a mapping".to_string())?;
        let Some(map) = conf.as_hash() else {
            return Err("invalid config: not a mapping".to_string());
        };

        let mut config = if let Some(extends) = yaml_get_str(map, "extends") {
            match extends {
                "default" => Self::built_in_default()?,
                "relaxed" => Self::from_source(RELAXED_CONF, None)?,
                name => {
                    let path = base_dir.map_or_else(|| PathBuf::from(name), |dir| dir.join(name));
                    Self::from_file(&path)?
                }
            }
        } else {
            Self::empty()?
        };

        if map_contains(map, "ignore") && map_contains(map, "ignore-from-file") {
            return Err(
                "invalid config: ignore and ignore-from-file keys cannot be used together".into(),
            );
        }
        if let Some(ignore) = yaml_get(map, "ignore") {
            let patterns = yaml_to_string_list(ignore, "ignore should contain file patterns")?;
            config.ignore = Some(compile_patterns(&patterns)?);
        }
        if let Some(ignore_from_file) = yaml_get(map, "ignore-from-file") {
            let files = yaml_to_string_list(
                ignore_from_file,
                "ignore-from-file should contain filename(s), either as a list or string",
            )?;
            let mut patterns = Vec::new();
            for file in files {
                let path = base_dir.map_or_else(|| PathBuf::from(&file), |dir| dir.join(&file));
                let bytes = fs::read(&path).map_err(|e| format!("invalid config: {e}"))?;
                let content = decode_bytes(&bytes).map_err(|e| format!("invalid config: {e}"))?;
                patterns.extend(content.lines().map(ToOwned::to_owned));
            }
            config.ignore = Some(compile_patterns(&patterns)?);
        }
        if let Some(yaml_files) = yaml_get(map, "yaml-files") {
            let patterns =
                yaml_to_string_list(yaml_files, "yaml-files should be a list of file patterns")?;
            config.yaml_files = compile_patterns(&patterns)?;
        }
        if let Some(locale) = yaml_get(map, "locale") {
            let Some(locale) = locale.as_str() else {
                return Err("invalid config: locale should be a string".into());
            };
            config.locale = Some(locale.to_string());
        }
        if let Some(rules) = yaml_get(map, "rules") {
            let Some(rule_map) = rules.as_hash() else {
                return Err("invalid config: rules should be a mapping".into());
            };
            for (key, value) in rule_map {
                let Some(rule_id) = key.as_str() else {
                    return Err("invalid config: rule names should be strings".into());
                };
                if !RULE_IDS.contains(&rule_id) {
                    return Err(format!("invalid config: no such rule: \"{rule_id}\""));
                }
                config.apply_rule_config(rule_id, value, base_dir)?;
            }
        }

        Ok(config)
    }

    fn built_in_default() -> Result<Self, String> {
        let mut config = Self::empty()?;
        let enabled_error = [
            "anchors",
            "braces",
            "brackets",
            "colons",
            "commas",
            "empty-lines",
            "hyphens",
            "indentation",
            "key-duplicates",
            "line-length",
            "new-line-at-end-of-file",
            "new-lines",
            "trailing-spaces",
        ];
        for id in enabled_error {
            config
                .rules
                .insert(id.to_string(), default_rule_config(id, true));
        }
        for id in [
            "comments",
            "comments-indentation",
            "document-start",
            "truthy",
        ] {
            let mut rule = default_rule_config(id, true);
            rule.level = Level::Warning;
            config.rules.insert(id.to_string(), rule);
        }
        Ok(config)
    }

    fn apply_rule_config(
        &mut self,
        rule_id: &str,
        value: &Yaml,
        base_dir: Option<&Path>,
    ) -> Result<(), String> {
        if value.as_str() == Some("disable") {
            let mut rule = self
                .rules
                .get(rule_id)
                .cloned()
                .unwrap_or_else(|| default_rule_config(rule_id, false));
            rule.enabled = false;
            self.rules.insert(rule_id.to_string(), rule);
            return Ok(());
        }
        if value.as_str() == Some("enable") {
            self.rules
                .insert(rule_id.to_string(), default_rule_config(rule_id, true));
            return Ok(());
        }

        let Some(map) = value.as_hash() else {
            return Err(format!(
                "invalid config: rule \"{rule_id}\": should be either \"enable\", \"disable\" or a mapping"
            ));
        };
        let mut rule = self
            .rules
            .get(rule_id)
            .cloned()
            .unwrap_or_else(|| default_rule_config(rule_id, true));
        rule.enabled = true;

        for (key, val) in map {
            let Some(opt_key) = key.as_str() else {
                return Err(format!(
                    "invalid config: option keys for rule \"{rule_id}\" should be strings"
                ));
            };
            match opt_key {
                "level" => {
                    rule.level = match val.as_str() {
                        Some("warning") => Level::Warning,
                        Some("error") => Level::Error,
                        _ => {
                            return Err(
                                "invalid config: level should be \"error\" or \"warning\"".into()
                            )
                        }
                    };
                }
                "ignore" => {
                    let patterns = yaml_to_string_list(val, "ignore should contain file patterns")?;
                    rule.ignore = Some(compile_patterns(&patterns)?);
                }
                "ignore-from-file" => {
                    let files = yaml_to_string_list(
                        val,
                        "ignore-from-file should contain valid filename(s), either as a list or string",
                    )?;
                    let mut patterns = Vec::new();
                    for file in files {
                        let path =
                            base_dir.map_or_else(|| PathBuf::from(&file), |dir| dir.join(&file));
                        let bytes = fs::read(&path).map_err(|e| format!("invalid config: {e}"))?;
                        let content =
                            decode_bytes(&bytes).map_err(|e| format!("invalid config: {e}"))?;
                        patterns.extend(content.lines().map(ToOwned::to_owned));
                    }
                    rule.ignore = Some(compile_patterns(&patterns)?);
                }
                _ => {
                    rule.options.insert(opt_key.to_string(), yaml_to_opt(val));
                }
            }
        }
        self.rules.insert(rule_id.to_string(), rule);
        Ok(())
    }

    pub fn is_yaml_file(&self, path: &Path) -> bool {
        let name = path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or_default();
        self.yaml_files.is_match(name)
    }

    pub fn is_file_ignored(&self, path: &Path) -> bool {
        self.ignore.as_ref().is_some_and(|ignore| {
            ignore.is_match(path) || path.to_str().is_some_and(|s| ignore.is_match(s))
        })
    }

    fn enabled_rule_ids(&self, filepath: Option<&str>) -> HashSet<String> {
        RULE_IDS
            .iter()
            .filter(|id| self.rule_enabled(id, filepath))
            .map(|id| (*id).to_string())
            .collect()
    }

    fn rule_enabled(&self, rule_id: &str, filepath: Option<&str>) -> bool {
        let Some(rule) = self.rules.get(rule_id) else {
            return false;
        };
        if !rule.enabled {
            return false;
        }
        if let (Some(ignore), Some(filepath)) = (&rule.ignore, filepath) {
            if ignore.is_match(filepath) {
                return false;
            }
        }
        true
    }

    fn rule(&self, rule_id: &str) -> Option<&RuleConfig> {
        self.rules.get(rule_id)
    }
}

fn default_rule_config(rule_id: &str, enabled: bool) -> RuleConfig {
    let mut options = HashMap::new();
    macro_rules! bool_opt {
        ($k:expr, $v:expr) => {
            options.insert($k.to_string(), Opt::Bool($v));
        };
    }
    macro_rules! int_opt {
        ($k:expr, $v:expr) => {
            options.insert($k.to_string(), Opt::Int($v));
        };
    }
    macro_rules! str_opt {
        ($k:expr, $v:expr) => {
            options.insert($k.to_string(), Opt::Str($v.to_string()));
        };
    }
    macro_rules! list_opt {
        ($k:expr, [$($v:expr),*]) => {
            options.insert($k.to_string(), Opt::List(vec![$($v.to_string()),*]));
        };
    }

    match rule_id {
        "anchors" => {
            bool_opt!("forbid-undeclared-aliases", true);
            bool_opt!("forbid-duplicated-anchors", false);
            bool_opt!("forbid-unused-anchors", false);
        }
        "braces" | "brackets" => {
            bool_opt!("forbid", false);
            int_opt!("min-spaces-inside", 0);
            int_opt!("max-spaces-inside", 0);
            int_opt!("min-spaces-inside-empty", -1);
            int_opt!("max-spaces-inside-empty", -1);
        }
        "colons" => {
            int_opt!("max-spaces-before", 0);
            int_opt!("max-spaces-after", 1);
        }
        "commas" => {
            int_opt!("max-spaces-before", 0);
            int_opt!("min-spaces-after", 1);
            int_opt!("max-spaces-after", 1);
        }
        "comments" => {
            bool_opt!("require-starting-space", true);
            bool_opt!("ignore-shebangs", true);
            int_opt!("min-spaces-from-content", 2);
        }
        "document-end" | "document-start" => {
            bool_opt!("present", true);
        }
        "empty-lines" => {
            int_opt!("max", 2);
            int_opt!("max-start", 0);
            int_opt!("max-end", 0);
        }
        "empty-values" => {
            bool_opt!("forbid-in-block-mappings", true);
            bool_opt!("forbid-in-flow-mappings", true);
            bool_opt!("forbid-in-block-sequences", true);
        }
        "float-values" => {
            bool_opt!("require-numeral-before-decimal", false);
            bool_opt!("forbid-scientific-notation", false);
            bool_opt!("forbid-nan", false);
            bool_opt!("forbid-inf", false);
        }
        "hyphens" => {
            int_opt!("max-spaces-after", 1);
        }
        "indentation" => {
            str_opt!("spaces", "consistent");
            bool_opt!("indent-sequences", true);
            bool_opt!("check-multi-line-strings", false);
        }
        "key-duplicates" => {
            bool_opt!("forbid-duplicated-merge-keys", false);
        }
        "key-ordering" => {
            list_opt!("ignored-keys", []);
        }
        "line-length" => {
            int_opt!("max", 80);
            bool_opt!("allow-non-breakable-words", true);
            bool_opt!("allow-non-breakable-inline-mappings", false);
        }
        "new-lines" => {
            str_opt!("type", "unix");
        }
        "octal-values" => {
            bool_opt!("forbid-implicit-octal", true);
            bool_opt!("forbid-explicit-octal", true);
        }
        "quoted-strings" => {
            str_opt!("quote-type", "any");
            bool_opt!("required", false);
            list_opt!("extra-required", []);
            list_opt!("extra-allowed", []);
            bool_opt!("allow-quoted-quotes", false);
            bool_opt!("check-keys", false);
        }
        "truthy" => {
            list_opt!("allowed-values", ["true", "false"]);
            bool_opt!("check-keys", true);
        }
        _ => {}
    }

    RuleConfig {
        enabled,
        level: Level::Error,
        options,
        ignore: None,
    }
}

fn yaml_get<'a>(map: &'a yaml_rust2::yaml::Hash, key: &str) -> Option<&'a Yaml> {
    map.get(&Yaml::String(key.to_string()))
}

fn yaml_get_str<'a>(map: &'a yaml_rust2::yaml::Hash, key: &str) -> Option<&'a str> {
    yaml_get(map, key).and_then(Yaml::as_str)
}

fn map_contains(map: &yaml_rust2::yaml::Hash, key: &str) -> bool {
    map.contains_key(&Yaml::String(key.to_string()))
}

fn yaml_to_string_list(value: &Yaml, err: &str) -> Result<Vec<String>, String> {
    if let Some(s) = value.as_str() {
        return Ok(s.lines().map(ToOwned::to_owned).collect());
    }
    if let Some(values) = value.as_vec() {
        let mut out = Vec::new();
        for item in values {
            let Some(s) = item.as_str() else {
                return Err(format!("invalid config: {err}"));
            };
            out.push(s.to_string());
        }
        return Ok(out);
    }
    Err(format!("invalid config: {err}"))
}

fn yaml_to_opt(value: &Yaml) -> Opt {
    if let Some(v) = value.as_bool() {
        Opt::Bool(v)
    } else if let Some(v) = value.as_i64() {
        Opt::Int(v)
    } else if let Some(v) = value.as_str() {
        Opt::Str(v.to_string())
    } else if let Some(values) = value.as_vec() {
        Opt::List(
            values
                .iter()
                .filter_map(|v| v.as_str().map(ToOwned::to_owned))
                .collect(),
        )
    } else {
        Opt::Str(format!("{value:?}"))
    }
}

fn compile_patterns(patterns: &[String]) -> Result<GlobSet, String> {
    let mut builder = GlobSetBuilder::new();
    for pattern in patterns
        .iter()
        .filter(|p| !p.trim().is_empty() && !p.trim_start().starts_with('#'))
    {
        let glob = GlobBuilder::new(pattern)
            .literal_separator(false)
            .backslash_escape(true)
            .build()
            .map_err(|e| format!("invalid config: invalid glob \"{pattern}\": {e}"))?;
        builder.add(glob);
    }
    builder
        .build()
        .map_err(|e| format!("invalid config: invalid glob set: {e}"))
}

pub fn find_project_config_filepath(path: &Path) -> Option<PathBuf> {
    for filename in [".yamllint", ".yamllint.yaml", ".yamllint.yml"] {
        let filepath = path.join(filename);
        if filepath.is_file() {
            return Some(filepath);
        }
    }
    let abs = fs::canonicalize(path).ok()?;
    let home = env::var_os("HOME").and_then(|h| fs::canonicalize(h).ok());
    if home.as_ref().is_some_and(|h| *h == abs) {
        return None;
    }
    let parent = path.parent()?;
    if parent == path {
        return None;
    }
    find_project_config_filepath(parent)
}

fn decode_bytes(bytes: &[u8]) -> Result<String, String> {
    if bytes.starts_with(&[0x00, 0x00, 0xFE, 0xFF]) {
        return decode_utf32(&bytes[4..], true);
    }
    if bytes.starts_with(&[0xFF, 0xFE, 0x00, 0x00]) {
        return decode_utf32(&bytes[4..], false);
    }
    if bytes.starts_with(&[0xFE, 0xFF]) {
        return decode_utf16(&bytes[2..], true);
    }
    if bytes.starts_with(&[0xFF, 0xFE]) {
        return decode_utf16(&bytes[2..], false);
    }
    if bytes.starts_with(&[0xEF, 0xBB, 0xBF]) {
        return String::from_utf8(bytes[3..].to_vec()).map_err(|e| e.to_string());
    }
    if bytes.len() >= 4 && bytes.starts_with(&[0x00, 0x00, 0x00]) {
        return decode_utf32(bytes, true);
    }
    if bytes.len() >= 4 && bytes[1..4] == [0x00, 0x00, 0x00] {
        return decode_utf32(bytes, false);
    }
    if bytes.len() >= 2 && bytes[0] == 0x00 {
        return decode_utf16(bytes, true);
    }
    if bytes.len() >= 2 && bytes[1] == 0x00 {
        return decode_utf16(bytes, false);
    }
    String::from_utf8(bytes.to_vec()).map_err(|e| e.to_string())
}

fn decode_utf16(bytes: &[u8], be: bool) -> Result<String, String> {
    if !bytes.len().is_multiple_of(2) {
        return Err("invalid utf-16 length".into());
    }
    let mut units = Vec::with_capacity(bytes.len() / 2);
    for chunk in bytes.chunks_exact(2) {
        let unit = if be {
            u16::from_be_bytes([chunk[0], chunk[1]])
        } else {
            u16::from_le_bytes([chunk[0], chunk[1]])
        };
        units.push(unit);
    }
    String::from_utf16(&units).map_err(|e| e.to_string())
}

fn decode_utf32(bytes: &[u8], be: bool) -> Result<String, String> {
    if !bytes.len().is_multiple_of(4) {
        return Err("invalid utf-32 length".into());
    }
    let mut out = String::new();
    for chunk in bytes.chunks_exact(4) {
        let value = if be {
            u32::from_be_bytes([chunk[0], chunk[1], chunk[2], chunk[3]])
        } else {
            u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]])
        };
        let Some(ch) = char::from_u32(value) else {
            return Err(format!("invalid utf-32 code point: {value}"));
        };
        out.push(ch);
    }
    Ok(out)
}

#[derive(Clone, Debug)]
struct LineInfo<'a> {
    no: usize,
    start: usize,
    end: usize,
    content: &'a str,
}

fn line_infos(src: &str) -> Vec<LineInfo<'_>> {
    let mut lines = Vec::new();
    let mut line_no = 1;
    let mut cur = 0;
    for (idx, byte) in src.bytes().enumerate() {
        if byte == b'\n' {
            let end = if idx > 0 && src.as_bytes()[idx - 1] == b'\r' {
                idx - 1
            } else {
                idx
            };
            lines.push(LineInfo {
                no: line_no,
                start: cur,
                end,
                content: &src[cur..end],
            });
            cur = idx + 1;
            line_no += 1;
        }
    }
    lines.push(LineInfo {
        no: line_no,
        start: cur,
        end: src.len(),
        content: &src[cur..],
    });
    lines
}

#[derive(Clone, Debug)]
struct Tok {
    line: usize,
    col0: usize,
    byte: usize,
    kind: TokenType,
}

fn scan_tokens(src: &str) -> Vec<Tok> {
    let mut scanner = Scanner::new(src.chars());
    let mut out = Vec::new();
    for Token(marker, kind) in &mut scanner {
        let line = marker.line();
        let col0 = marker.col();
        let byte = byte_for_line_col(src, line, col0);
        out.push(Tok {
            line,
            col0,
            byte,
            kind,
        });
    }
    out
}

fn syntax_error(src: &str) -> Option<Problem> {
    if let Some(problem) = tab_syntax_error(src) {
        return Some(problem);
    }
    if let Some(problem) = explicit_document_end_followed_by_content(src) {
        return Some(problem);
    }
    let mut parser = Parser::new_from_str(src);
    loop {
        match parser.next_token() {
            Ok((Event::StreamEnd, _)) => return None,
            Ok(_) => {}
            Err(err) => {
                let mark = err.marker();
                if source_has_empty_multiline_flow(src) {
                    return None;
                }
                if err.info().contains("unknown anchor") {
                    return None;
                }
                let line = mark.line();
                let mut column = mark.col() + 1;
                if err.info().contains("did not find expected key") {
                    if let Some(info) = line_infos(src).into_iter().find(|info| info.no == line) {
                        let indent = info.content.chars().take_while(|ch| *ch == ' ').count();
                        if info.content[indent..].starts_with('-') {
                            column = indent + 1;
                        }
                    }
                }
                return Some(Problem::new(
                    line,
                    column,
                    format!("syntax error: {} (syntax)", err.info()),
                    None,
                    Level::Error,
                ));
            }
        }
    }
}

fn explicit_document_end_followed_by_content(src: &str) -> Option<Problem> {
    let mut after_document_end = false;
    for line in line_infos(src) {
        let trimmed = line.content.trim_start();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if after_document_end && !trimmed.starts_with("---") && !trimmed.starts_with('%') {
            return Some(Problem::new(
                line.no,
                line.content.chars().take_while(|ch| ch.is_whitespace()).count() + 1,
                "syntax error: expected '<document start>', but found '<block mapping start>' (syntax)",
                None,
                Level::Error,
            ));
        }
        after_document_end = trimmed.starts_with("...");
    }
    None
}

fn tab_syntax_error(src: &str) -> Option<Problem> {
    for line in line_infos(src) {
        let mut in_single = false;
        let mut in_double = false;
        let mut escaped = false;
        for (byte, ch) in line.content.char_indices() {
            if in_double {
                if escaped {
                    escaped = false;
                } else if ch == '\\' {
                    escaped = true;
                } else if ch == '"' {
                    in_double = false;
                }
                continue;
            }
            if in_single {
                if ch == '\'' {
                    in_single = false;
                }
                continue;
            }
            match ch {
                '"' => in_double = true,
                '\'' => in_single = true,
                '\t' => {
                    return Some(Problem::new(
                        line.no,
                        line.content[..byte].chars().count() + 1,
                        "syntax error: found character '\\t' that cannot start any token (syntax)",
                        None,
                        Level::Error,
                    ));
                }
                _ => {}
            }
        }
    }
    None
}

pub fn run_lint(input: &[u8], conf: &Config, filepath: Option<&str>) -> Vec<Problem> {
    let Ok(src) = decode_bytes(input) else {
        return vec![Problem::new(
            1,
            1,
            "syntax error: invalid character encoding (syntax)",
            None,
            Level::Error,
        )];
    };
    if conf.is_file_ignored(Path::new(filepath.unwrap_or_default())) {
        return Vec::new();
    }
    if line_infos(&src).first().is_some_and(|line| {
        Regex::new(r"^#\s*yamllint disable-file\s*$")
            .unwrap()
            .is_match(line.content)
    }) {
        return Vec::new();
    }

    let lines = line_infos(&src);
    let tokens = scan_tokens(&src);
    let comments = filter_scalar_comments(&src, &tokens, find_comments(&src, &lines));
    let mut problems = Vec::new();

    run_line_rules(&src, &lines, &tokens, conf, filepath, &mut problems);
    run_comment_rules(&src, &lines, &comments, conf, filepath, &mut problems);
    run_token_rules(&src, &tokens, conf, filepath, &mut problems);
    let syntax = syntax_error(&src);
    let invalid_quoted_indent = syntax
        .as_ref()
        .filter(|problem| {
            problem
                .desc
                .contains("invalid indentation in quoted scalar")
        })
        .map(|problem| (problem.line, problem.column));
    let invalid_flow_indent = syntax
        .as_ref()
        .is_some_and(|problem| problem.desc.contains("invalid indentation"));
    if let Some((line, column)) = invalid_quoted_indent {
        run_quoted_scalar_indentation_fallback(&src, line, column, conf, filepath, &mut problems);
    }
    if invalid_flow_indent {
        run_flow_end_indentation_fallback(&src, conf, filepath, &mut problems);
    }
    let suppress_invalid_indent_syntax = syntax.as_ref().is_some_and(|syntax| {
        syntax.desc.contains("invalid indentation")
            && problems.iter().any(|problem| {
                problem.line == syntax.line
                    && problem.column == syntax.column
                    && problem.rule.as_deref() == Some("indentation")
            })
    });
    insert_syntax_error(
        &mut problems,
        if invalid_quoted_indent.is_some() || suppress_invalid_indent_syntax {
            None
        } else {
            syntax
        },
    );
    problems = apply_directives(problems, &comments, conf, filepath);
    problems.sort_by(|a, b| {
        a.line
            .cmp(&b.line)
            .then(a.column.cmp(&b.column))
            .then(a.rule.cmp(&b.rule))
    });
    problems
}

fn insert_syntax_error(problems: &mut Vec<Problem>, syntax: Option<Problem>) {
    let Some(mut syntax) = syntax else {
        return;
    };
    problems.sort_by_key(|p| (p.line, p.column));
    if let Some(index) = problems.iter().position(|problem| {
        problem.line == syntax.line
            && problem.column <= syntax.column
            && problem.rule.as_deref() == Some("indentation")
    }) {
        syntax.column = problems[index].column;
        problems.remove(index);
        problems.insert(index, syntax);
        return;
    }
    if let Some(index) = problems.iter().position(|problem| {
        syntax.line < problem.line
            || (syntax.line == problem.line && syntax.column <= problem.column)
    }) {
        problems.remove(index);
        problems.insert(index, syntax);
    } else {
        problems.push(syntax);
    }
}

fn run_quoted_scalar_indentation_fallback(
    src: &str,
    syntax_line: usize,
    syntax_column: usize,
    conf: &Config,
    filepath: Option<&str>,
    problems: &mut Vec<Problem>,
) {
    if !active(conf, "indentation", filepath) {
        return;
    }
    let rule = conf.rule("indentation").unwrap();
    if !rule.opt_bool("check-multi-line-strings", false) {
        return;
    }
    let lines = line_infos(src);
    let Some(start_index) = lines.iter().position(|line| line.no == syntax_line) else {
        return;
    };
    let start = &lines[start_index];
    let quote_col = syntax_column.saturating_sub(1);
    let Some(quote_byte) = char_byte_at_column(start.content, quote_col) else {
        return;
    };
    let quote = start.content[quote_byte..].chars().next();
    if !matches!(quote, Some('"') | Some('\'')) {
        return;
    }
    let quote = quote.unwrap();
    let expected = quote_col + 1;
    for line in lines.iter().skip(start_index + 1) {
        if line.content.trim().is_empty() {
            continue;
        }
        let indent = line.content.chars().take_while(|ch| *ch == ' ').count();
        if indent != expected {
            problems.push(problem(
                line.no,
                indent + 1,
                format!("wrong indentation: expected {expected} but found {indent}"),
                "indentation",
                rule,
            ));
        }
        if line_closes_quoted_scalar(line.content, quote) {
            break;
        }
    }
}

fn char_byte_at_column(text: &str, column: usize) -> Option<usize> {
    text.char_indices()
        .nth(column)
        .map(|(idx, _)| idx)
        .or_else(|| (column == text.chars().count()).then_some(text.len()))
}

fn line_closes_quoted_scalar(text: &str, quote: char) -> bool {
    let mut chars = text.char_indices().peekable();
    let mut escaped = false;
    while let Some((_, ch)) = chars.next() {
        if quote == '"' {
            if escaped {
                escaped = false;
                continue;
            }
            if ch == '\\' {
                escaped = true;
                continue;
            }
        } else if ch == '\'' && chars.peek().is_some_and(|(_, next)| *next == '\'') {
            let _ = chars.next();
            continue;
        }
        if ch == quote {
            return true;
        }
    }
    false
}

fn run_flow_end_indentation_fallback(
    src: &str,
    conf: &Config,
    filepath: Option<&str>,
    problems: &mut Vec<Problem>,
) {
    if !active(conf, "indentation", filepath) {
        return;
    }
    let rule = conf.rule("indentation").unwrap();
    let mut stack: Vec<(char, usize)> = Vec::new();
    for line in line_infos(src) {
        let indent = line.content.chars().take_while(|ch| *ch == ' ').count();
        let first_non_space = line.content[indent..].chars().next();
        if matches!(first_non_space, Some(']' | '}')) {
            if let Some((_, expected)) = stack.last() {
                if indent != *expected
                    && !problems.iter().any(|problem| {
                        problem.line == line.no
                            && problem.column == indent + 1
                            && problem.rule.as_deref() == Some("indentation")
                    })
                {
                    problems.push(problem(
                        line.no,
                        indent + 1,
                        format!("wrong indentation: expected {expected} but found {indent}"),
                        "indentation",
                        rule,
                    ));
                }
            }
        }
        update_flow_stack_from_line(line.content, indent, &mut stack);
    }
}

fn update_flow_stack_from_line(text: &str, line_indent: usize, stack: &mut Vec<(char, usize)>) {
    let mut in_single = false;
    let mut in_double = false;
    let mut escaped = false;
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        if in_double {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_double = false;
            }
            continue;
        }
        if in_single {
            if ch == '\'' && chars.peek() == Some(&'\'') {
                let _ = chars.next();
            } else if ch == '\'' {
                in_single = false;
            }
            continue;
        }
        match ch {
            '#' => break,
            '\'' => in_single = true,
            '"' => in_double = true,
            '[' | '{' => stack.push((ch, line_indent)),
            ']' if stack.last().is_some_and(|(open, _)| *open == '[') => {
                stack.pop();
            }
            '}' if stack.last().is_some_and(|(open, _)| *open == '{') => {
                stack.pop();
            }
            _ => {}
        }
    }
}

fn run_line_rules(
    src: &str,
    lines: &[LineInfo<'_>],
    tokens: &[Tok],
    conf: &Config,
    filepath: Option<&str>,
    problems: &mut Vec<Problem>,
) {
    if active(conf, "trailing-spaces", filepath) {
        let rule = conf.rule("trailing-spaces").unwrap();
        for line in lines {
            if line.content.is_empty() {
                continue;
            }
            let trimmed = line.content.trim_end_matches([' ', '\t']);
            if trimmed.len() != line.content.len() {
                let col = trimmed.chars().count() + 1;
                problems.push(problem(
                    line.no,
                    col,
                    "trailing spaces",
                    "trailing-spaces",
                    rule,
                ));
            }
        }
    }

    if active(conf, "new-line-at-end-of-file", filepath) && !src.is_empty() && !src.ends_with('\n')
    {
        let rule = conf.rule("new-line-at-end-of-file").unwrap();
        if let Some(line) = lines.last() {
            problems.push(problem(
                line.no,
                line.content.chars().count() + 1,
                "no new line character at the end of file",
                "new-line-at-end-of-file",
                rule,
            ));
        }
    }

    if active(conf, "new-lines", filepath) {
        let rule = conf.rule("new-lines").unwrap();
        let expected = match rule.opt_str("type", "unix") {
            "dos" => "\r\n",
            "platform" if cfg!(windows) => "\r\n",
            _ => "\n",
        };
        if let Some(first) = lines.first() {
            if first.end < src.len() && !src[first.end..].starts_with(expected) {
                let expected_display = if expected == "\r\n" { "\\r\\n" } else { "\\n" };
                problems.push(problem(
                    1,
                    first.content.chars().count() + 1,
                    format!("wrong new line character: expected {expected_display}"),
                    "new-lines",
                    rule,
                ));
            }
        }
    }

    if active(conf, "empty-lines", filepath) {
        let rule = conf.rule("empty-lines").unwrap();
        run_empty_lines(lines, rule, problems);
    }

    if active(conf, "line-length", filepath) {
        let rule = conf.rule("line-length").unwrap();
        let max = rule.opt_int("max", 80).max(0) as usize;
        for line in lines {
            let len = line.content.chars().count();
            if len <= max {
                continue;
            }
            let allow_words = rule.opt_bool("allow-non-breakable-words", true)
                || rule.opt_bool("allow-non-breakable-inline-mappings", false);
            if allow_words && line_length_non_breakable_allowed(line.content, rule) {
                continue;
            }
            problems.push(problem(
                line.no,
                max + 1,
                format!("line too long ({len} > {max} characters)"),
                "line-length",
                rule,
            ));
        }
    }

    if active(conf, "indentation", filepath) {
        let rule = conf.rule("indentation").unwrap();
        run_indentation(src, tokens, rule, problems);
    }
}

fn run_empty_lines(lines: &[LineInfo<'_>], rule: &RuleConfig, problems: &mut Vec<Problem>) {
    let real_len = if lines.last().is_some_and(|l| l.start == l.end) {
        lines.len().saturating_sub(1)
    } else {
        lines.len()
    };
    if real_len == 1 && lines.first().is_some_and(|line| line.content.is_empty()) {
        return;
    }
    let mut i = 0;
    while i < real_len {
        if !lines[i].content.is_empty() {
            i += 1;
            continue;
        }
        let start = i;
        while i < real_len && lines[i].content.is_empty() {
            i += 1;
        }
        let end = i - 1;
        let count = end - start + 1;
        let max = if start == 0 {
            rule.opt_int("max-start", 0).max(0) as usize
        } else if i == real_len {
            rule.opt_int("max-end", 0).max(0) as usize
        } else {
            rule.opt_int("max", 2).max(0) as usize
        };
        if count > max {
            problems.push(problem(
                lines[end].no,
                1,
                format!("too many blank lines ({count} > {max})"),
                "empty-lines",
                rule,
            ));
        }
    }
}

fn line_length_non_breakable_allowed(content: &str, rule: &RuleConfig) -> bool {
    if content.ends_with(' ') || content.ends_with('\t') {
        return false;
    }
    let mut s = content.trim_start_matches(' ');
    if s.is_empty() {
        return false;
    }
    if s.starts_with('#') {
        s = s.trim_start_matches('#');
        if !s.is_empty() {
            s = &s[s.chars().next().unwrap().len_utf8()..];
        }
    } else if s.starts_with("- ") {
        s = &s[2..];
    }
    if !s.contains(' ') {
        return true;
    }
    if !rule.opt_bool("allow-non-breakable-inline-mappings", false) {
        return false;
    }
    s.split_once(':')
        .is_some_and(|(_, value)| !value.trim().contains(' '))
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum IndentParentKind {
    Root,
    BlockMap,
    FlowMap,
    BlockSeq,
    FlowSeq,
    BlockEntry,
    Key,
    Value,
}

#[derive(Clone, Debug)]
struct IndentParent {
    kind: IndentParentKind,
    indent: isize,
    line_indent: Option<usize>,
    explicit_key: bool,
    implicit_block_seq: bool,
}

impl IndentParent {
    fn new(kind: IndentParentKind, indent: isize) -> Self {
        Self {
            kind,
            indent,
            line_indent: None,
            explicit_key: false,
            implicit_block_seq: false,
        }
    }

    fn with_line_indent(kind: IndentParentKind, indent: isize, line_indent: usize) -> Self {
        Self {
            kind,
            indent,
            line_indent: Some(line_indent),
            explicit_key: false,
            implicit_block_seq: false,
        }
    }
}

#[derive(Clone, Debug)]
struct IndentContext {
    stack: Vec<IndentParent>,
    cur_line: usize,
    cur_line_indent: usize,
    spaces: Option<isize>,
    indent_sequences: IndentSequences,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum IndentSequences {
    True,
    False,
    Whatever,
    Consistent,
}

fn run_indentation(src: &str, tokens: &[Tok], rule: &RuleConfig, problems: &mut Vec<Problem>) {
    let mut context = IndentContext {
        stack: vec![IndentParent::new(IndentParentKind::Root, 0)],
        cur_line: 0,
        cur_line_indent: 0,
        spaces: match rule.options.get("spaces") {
            Some(Opt::Int(value)) if *value >= 0 => Some(*value as isize),
            Some(Opt::Str(value)) => value.parse::<isize>().ok(),
            _ => None,
        },
        indent_sequences: match rule.options.get("indent-sequences") {
            Some(Opt::Bool(false)) => IndentSequences::False,
            Some(Opt::Str(value)) if value == "whatever" => IndentSequences::Whatever,
            Some(Opt::Str(value)) if value == "consistent" => IndentSequences::Consistent,
            _ => IndentSequences::True,
        },
    };

    for (index, tok) in tokens.iter().enumerate() {
        let prev = index.checked_sub(1).and_then(|idx| tokens.get(idx));
        let next = tokens.get(index + 1);
        let nextnext = tokens.get(index + 2);
        run_indentation_token(
            src,
            tokens,
            index,
            tok,
            prev,
            next,
            nextnext,
            rule,
            &mut context,
            problems,
        );
    }
}

#[allow(
    clippy::if_same_then_else,
    clippy::too_many_arguments,
    clippy::while_let_loop
)]
fn run_indentation_token(
    src: &str,
    tokens: &[Tok],
    index: usize,
    tok: &Tok,
    prev: Option<&Tok>,
    next: Option<&Tok>,
    nextnext: Option<&Tok>,
    rule: &RuleConfig,
    context: &mut IndentContext,
    problems: &mut Vec<Problem>,
) {
    if matches!(tok.kind, TokenType::FlowMappingStart)
        && next.is_some_and(|n| {
            matches!(n.kind, TokenType::Key) && n.line == tok.line && n.col0 < tok.col0
        })
    {
        return;
    }
    let visible = indent_token_visible(tok);
    let tok_line = indent_token_line(src, tok);
    let first_in_line = visible && tok_line > context.cur_line;
    let found_indentation = indent_token_col(src, tok);

    if first_in_line {
        let mut expected = context.stack.last().map_or(0, |p| p.indent);
        if matches!(
            tok.kind,
            TokenType::FlowMappingEnd | TokenType::FlowSequenceEnd
        ) {
            expected = context
                .stack
                .last()
                .and_then(|p| p.line_indent)
                .unwrap_or(found_indentation) as isize;
        } else if context.stack.last().is_some_and(|p| {
            p.kind == IndentParentKind::Key
                && p.explicit_key
                && !matches!(tok.kind, TokenType::Value)
        }) {
            expected = detect_indent(context, expected, found_indentation);
        }

        if expected >= 0 && found_indentation as isize != expected {
            problems.push(problem(
                tok_line,
                found_indentation + 1,
                format!("wrong indentation: expected {expected} but found {found_indentation}"),
                "indentation",
                rule,
            ));
        } else if expected < 0 {
            problems.push(problem(
                tok_line,
                found_indentation + 1,
                format!(
                    "wrong indentation: expected at least {}",
                    found_indentation + 1
                ),
                "indentation",
                rule,
            ));
        }
    }

    if rule.opt_bool("check-multi-line-strings", false) {
        check_scalar_indentation(src, tokens, index, tok, rule, context, problems);
    }

    if visible {
        context.cur_line = token_real_end_line(src, tokens, index);
        if first_in_line {
            context.cur_line_indent = found_indentation;
        }
    }

    match tok.kind {
        TokenType::BlockMappingStart => {
            let indent = next
                .filter(|n| n.line == tok.line && matches!(n.kind, TokenType::Key))
                .map(|n| indent_token_col(src, n))
                .unwrap_or(found_indentation);
            context.stack.push(IndentParent::new(
                IndentParentKind::BlockMap,
                indent as isize,
            ));
        }
        TokenType::FlowMappingStart => {
            let effective_next = skip_implicit_flow_mapping_start(next, nextnext);
            let indent = if effective_next.is_some_and(|n| n.line == tok.line) {
                effective_next.map_or(found_indentation, |n| indent_token_col(src, n))
            } else {
                let next_col =
                    effective_next.map_or(found_indentation, |n| indent_token_col(src, n));
                detect_indent(context, context.cur_line_indent as isize, next_col) as usize
            };
            context.stack.push(IndentParent::with_line_indent(
                IndentParentKind::FlowMap,
                indent as isize,
                context.cur_line_indent,
            ));
        }
        TokenType::BlockSequenceStart => {
            context.stack.push(IndentParent::new(
                IndentParentKind::BlockSeq,
                found_indentation as isize,
            ));
        }
        TokenType::BlockEntry
            if next.is_some_and(|n| {
                !matches!(n.kind, TokenType::BlockEntry | TokenType::BlockEnd)
            }) =>
        {
            if context
                .stack
                .last()
                .is_none_or(|p| p.kind != IndentParentKind::BlockSeq)
            {
                let mut parent =
                    IndentParent::new(IndentParentKind::BlockSeq, found_indentation as isize);
                parent.implicit_block_seq = true;
                context.stack.push(parent);
            }
            let next = next.unwrap();
            let next_col = indent_token_col(src, next);
            let next_line = indent_token_line(src, next);
            let indent = if next_line == token_real_end_line(src, tokens, index)
                || next_col == found_indentation
            {
                next_col as isize
            } else {
                detect_indent(context, found_indentation as isize, next_col)
            };
            context
                .stack
                .push(IndentParent::new(IndentParentKind::BlockEntry, indent));
        }
        TokenType::FlowSequenceStart => {
            let effective_next = skip_implicit_flow_mapping_start(next, nextnext);
            let indent = if effective_next.is_some_and(|n| n.line == tok.line) {
                effective_next.map_or(found_indentation, |n| indent_token_col(src, n))
            } else {
                let next_col =
                    effective_next.map_or(found_indentation, |n| indent_token_col(src, n));
                detect_indent(context, context.cur_line_indent as isize, next_col) as usize
            };
            context.stack.push(IndentParent::with_line_indent(
                IndentParentKind::FlowSeq,
                indent as isize,
                context.cur_line_indent,
            ));
        }
        TokenType::Key => {
            let indent = context.stack.last().map_or(0, |p| p.indent);
            let mut parent = IndentParent::new(IndentParentKind::Key, indent);
            parent.explicit_key = explicit_key(src, tok);
            context.stack.push(parent);
        }
        TokenType::Value => {
            if context
                .stack
                .last()
                .is_none_or(|p| p.kind != IndentParentKind::Key)
            {
                return;
            }
            let mut effective_next = next;
            if next.is_some_and(|n| matches!(n.kind, TokenType::Anchor(_) | TokenType::Tag(_, _))) {
                if let (Some(prev), Some(next), Some(nextnext)) = (prev, next, nextnext) {
                    if next.line == prev.line && next.line < nextnext.line {
                        effective_next = Some(nextnext);
                    }
                }
            }
            if let Some(next) = effective_next {
                if !matches!(
                    next.kind,
                    TokenType::BlockEnd
                        | TokenType::FlowMappingEnd
                        | TokenType::FlowSequenceEnd
                        | TokenType::Key
                ) {
                    let key_parent = context.stack.last().cloned().unwrap();
                    let prev_line = prev.map_or(tok.line, |p| indent_token_line(src, p));
                    let next_line = indent_token_line(src, next);
                    let next_col = indent_token_col(src, next);
                    let indent = if key_parent.explicit_key {
                        detect_indent(context, key_parent.indent, next_col)
                    } else if next_line == prev_line {
                        next_col as isize
                    } else if matches!(
                        next.kind,
                        TokenType::BlockSequenceStart | TokenType::BlockEntry
                    ) {
                        match context.indent_sequences {
                            IndentSequences::False => key_parent.indent,
                            IndentSequences::True => {
                                if context.spaces.is_none()
                                    && next_col as isize - key_parent.indent == 0
                                {
                                    -1
                                } else {
                                    detect_indent(context, key_parent.indent, next_col)
                                }
                            }
                            IndentSequences::Whatever | IndentSequences::Consistent => {
                                if next_col as isize == key_parent.indent {
                                    if context.indent_sequences == IndentSequences::Consistent {
                                        context.indent_sequences = IndentSequences::False;
                                    }
                                    key_parent.indent
                                } else {
                                    if context.indent_sequences == IndentSequences::Consistent {
                                        context.indent_sequences = IndentSequences::True;
                                    }
                                    detect_indent(context, key_parent.indent, next_col)
                                }
                            }
                        }
                    } else {
                        detect_indent(context, key_parent.indent, next_col)
                    };
                    context
                        .stack
                        .push(IndentParent::new(IndentParentKind::Value, indent));
                }
            }
        }
        _ => {}
    }

    let mut consumed_current_token = false;
    loop {
        let Some(top) = context.stack.last() else {
            break;
        };
        if top.kind == IndentParentKind::FlowSeq
            && matches!(tok.kind, TokenType::FlowSequenceEnd)
            && !consumed_current_token
        {
            context.stack.pop();
            consumed_current_token = true;
        } else if top.kind == IndentParentKind::FlowMap
            && matches!(tok.kind, TokenType::FlowMappingEnd)
            && !consumed_current_token
        {
            context.stack.pop();
            consumed_current_token = true;
        } else if matches!(
            top.kind,
            IndentParentKind::BlockMap | IndentParentKind::BlockSeq
        ) && matches!(tok.kind, TokenType::BlockEnd)
            && !top.implicit_block_seq
            && !consumed_current_token
        {
            context.stack.pop();
            consumed_current_token = true;
        } else if top.kind == IndentParentKind::BlockEntry
            && context
                .stack
                .get(context.stack.len().saturating_sub(2))
                .is_some_and(|p| p.implicit_block_seq)
            && !matches!(
                tok.kind,
                TokenType::BlockEntry | TokenType::Anchor(_) | TokenType::Tag(_, _)
            )
            && !next.is_some_and(|n| matches!(n.kind, TokenType::BlockEntry))
        {
            context.stack.pop();
            context.stack.pop();
        } else if top.kind == IndentParentKind::BlockEntry
            && next.is_some_and(|n| matches!(n.kind, TokenType::BlockEntry | TokenType::BlockEnd))
        {
            context.stack.pop();
        } else if top.kind == IndentParentKind::Value
            && !matches!(
                tok.kind,
                TokenType::Value | TokenType::Anchor(_) | TokenType::Tag(_, _)
            )
        {
            context.stack.pop();
            if context
                .stack
                .last()
                .is_some_and(|p| p.kind == IndentParentKind::Key)
            {
                context.stack.pop();
            }
        } else if top.kind == IndentParentKind::Key
            && next.is_some_and(|n| {
                matches!(
                    n.kind,
                    TokenType::BlockEnd
                        | TokenType::FlowMappingEnd
                        | TokenType::FlowSequenceEnd
                        | TokenType::Key
                )
            })
        {
            context.stack.pop();
        } else {
            break;
        }
    }
}

fn indent_token_visible(tok: &Tok) -> bool {
    !matches!(
        tok.kind,
        TokenType::StreamStart(_) | TokenType::StreamEnd | TokenType::BlockEnd
    ) && !matches!(&tok.kind, TokenType::Scalar(_, value) if value.is_empty())
}

fn skip_implicit_flow_mapping_start<'a>(
    next: Option<&'a Tok>,
    nextnext: Option<&'a Tok>,
) -> Option<&'a Tok> {
    if next.is_some_and(|n| matches!(n.kind, TokenType::FlowMappingStart))
        && nextnext.is_some_and(|n| {
            matches!(n.kind, TokenType::Key)
                && next.is_some_and(|start| n.line == start.line && n.col0 < start.col0)
        })
    {
        nextnext
    } else {
        next
    }
}

fn indent_token_col(src: &str, tok: &Tok) -> usize {
    if matches!(tok.kind, TokenType::BlockEntry) {
        block_entry_hyphen_byte(src, tok)
            .map(|byte| line_col0(src, byte))
            .unwrap_or(tok.col0)
    } else if matches!(
        tok.kind,
        TokenType::Scalar(TScalarStyle::Folded | TScalarStyle::Literal, _)
    ) {
        scalar_indicator_byte(src, tok)
            .map(|byte| line_col0(src, byte))
            .unwrap_or(tok.col0)
    } else if matches!(tok.kind, TokenType::BlockMappingStart) {
        line_indent_at(src, tok.byte)
    } else {
        tok.col0
    }
}

fn indent_token_line(src: &str, tok: &Tok) -> usize {
    if matches!(
        tok.kind,
        TokenType::Scalar(TScalarStyle::Folded | TScalarStyle::Literal, _)
    ) {
        scalar_indicator_byte(src, tok)
            .map(|byte| line_no_at(src, byte))
            .unwrap_or(tok.line)
    } else {
        tok.line
    }
}

fn line_indent_at(src: &str, byte: usize) -> usize {
    let line_start = src[..byte].rfind('\n').map_or(0, |idx| idx + 1);
    src[line_start..]
        .chars()
        .take_while(|ch| *ch == ' ')
        .count()
}

fn line_no_at(src: &str, byte: usize) -> usize {
    src[..byte].bytes().filter(|b| *b == b'\n').count() + 1
}

fn scalar_indicator_byte(src: &str, tok: &Tok) -> Option<usize> {
    let prefix = &src[..tok.byte];
    for line in line_infos(prefix).into_iter().rev() {
        let trimmed = line.content.trim_start();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if let Some(pos) = line
            .content
            .char_indices()
            .find(|(_, ch)| matches!(ch, '|' | '>'))
            .map(|(idx, _)| idx)
        {
            return Some(line.start + pos);
        }
        break;
    }
    None
}

fn detect_indent(context: &mut IndentContext, base_indent: isize, found_indent: usize) -> isize {
    if context.spaces.is_none() {
        context.spaces = Some(found_indent as isize - base_indent);
    }
    base_indent + context.spaces.unwrap_or(0)
}

fn explicit_key(src: &str, tok: &Tok) -> bool {
    src[tok.byte..].starts_with('?')
}

fn token_real_end_line(src: &str, tokens: &[Tok], index: usize) -> usize {
    let tok = &tokens[index];
    if let TokenType::Scalar(style, _) = tok.kind {
        if matches!(
            style,
            TScalarStyle::SingleQuoted | TScalarStyle::DoubleQuoted
        ) {
            if let Some(raw) = scalar_raw(src, tok) {
                return tok.line + raw.bytes().filter(|b| *b == b'\n').count();
            }
        }
        if let Some(next) = tokens.get(index + 1) {
            if next.line > tok.line {
                return next.line - 1;
            }
        }
    }
    tok.line
}

fn check_scalar_indentation(
    src: &str,
    tokens: &[Tok],
    index: usize,
    tok: &Tok,
    rule: &RuleConfig,
    context: &mut IndentContext,
    problems: &mut Vec<Problem>,
) {
    let TokenType::Scalar(style, _) = tok.kind else {
        return;
    };
    let end_line = token_real_end_line(src, tokens, index);
    if tok.line >= end_line {
        return;
    }
    let mut expected_indent = None;
    let first_checked_line = if matches!(style, TScalarStyle::Folded | TScalarStyle::Literal) {
        tok.line
    } else {
        tok.line + 1
    };
    for line in line_infos(src)
        .into_iter()
        .filter(|line| line.no >= first_checked_line && line.no <= end_line)
    {
        if line.content.trim().is_empty() {
            continue;
        }
        let indent = line.content.chars().take_while(|ch| *ch == ' ').count();
        if expected_indent.is_none() {
            expected_indent = Some(compute_scalar_expected_indent(
                style,
                tok,
                indent_token_col(src, tok),
                indent,
                context,
            ));
        }
        let expected = expected_indent.unwrap();
        if indent as isize != expected {
            problems.push(problem(
                line.no,
                indent + 1,
                format!("wrong indentation: expected {expected} but found {indent}"),
                "indentation",
                rule,
            ));
        }
    }
}

fn compute_scalar_expected_indent(
    style: TScalarStyle,
    tok: &Tok,
    scalar_col: usize,
    found_indent: usize,
    context: &mut IndentContext,
) -> isize {
    match style {
        TScalarStyle::Plain => tok.col0 as isize,
        TScalarStyle::SingleQuoted | TScalarStyle::DoubleQuoted => tok.col0 as isize + 1,
        TScalarStyle::Folded | TScalarStyle::Literal => {
            let top = context.stack.last().cloned();
            let indicator_col = scalar_col as isize;
            let base = match top.as_ref().map(|p| p.kind) {
                Some(IndentParentKind::BlockEntry | IndentParentKind::Key) => indicator_col,
                Some(IndentParentKind::Value) => {
                    if tok.line > context.cur_line {
                        top.unwrap().indent
                    } else if context
                        .stack
                        .get(context.stack.len().saturating_sub(2))
                        .is_some_and(|p| p.explicit_key)
                    {
                        indicator_col
                    } else {
                        context
                            .stack
                            .get(context.stack.len().saturating_sub(2))
                            .map_or(indicator_col, |p| p.indent)
                    }
                }
                Some(_) => top.unwrap().indent,
                None => 0,
            };
            detect_indent(context, base, found_indent)
        }
    }
}

#[derive(Clone, Debug)]
struct CommentInfo {
    line: usize,
    column: usize,
    byte: usize,
    text: String,
    inline: bool,
}

fn find_comments(_src: &str, lines: &[LineInfo<'_>]) -> Vec<CommentInfo> {
    let mut out = Vec::new();
    for line in lines {
        if let Some(rel_byte) = find_comment_start(line.content) {
            let prefix = &line.content[..rel_byte];
            out.push(CommentInfo {
                line: line.no,
                column: prefix.chars().count() + 1,
                byte: line.start + rel_byte,
                text: line.content[rel_byte..].to_string(),
                inline: !prefix.trim().is_empty(),
            });
        }
    }
    out
}

fn find_comment_start(line: &str) -> Option<usize> {
    let mut in_single = false;
    let mut in_double = false;
    let mut escaped = false;
    for (idx, ch) in line.char_indices() {
        if in_double {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_double = false;
            }
            continue;
        }
        if in_single {
            if ch == '\'' {
                in_single = false;
            }
            continue;
        }
        match ch {
            '\'' => in_single = true,
            '"' => in_double = true,
            '#' => return Some(idx),
            _ => {}
        }
    }
    None
}

fn filter_scalar_comments(
    src: &str,
    tokens: &[Tok],
    comments: Vec<CommentInfo>,
) -> Vec<CommentInfo> {
    let scalar_spans: Vec<(usize, usize)> = tokens
        .iter()
        .enumerate()
        .filter_map(|(index, tok)| {
            if matches!(
                tok.kind,
                TokenType::Scalar(TScalarStyle::Folded | TScalarStyle::Literal, _)
            ) {
                Some((tok.line, token_real_end_line(src, tokens, index)))
            } else {
                None
            }
        })
        .collect();
    comments
        .into_iter()
        .filter(|comment| {
            !scalar_spans
                .iter()
                .any(|(start, end)| comment.line >= *start && comment.line <= *end)
        })
        .collect()
}

fn run_comment_rules(
    src: &str,
    lines: &[LineInfo<'_>],
    comments: &[CommentInfo],
    conf: &Config,
    filepath: Option<&str>,
    problems: &mut Vec<Problem>,
) {
    if active(conf, "comments", filepath) {
        let rule = conf.rule("comments").unwrap();
        for comment in comments {
            let min_spaces = rule.opt_int("min-spaces-from-content", 2);
            if min_spaces != -1 && comment.inline {
                let spaces = src[..comment.byte]
                    .chars()
                    .rev()
                    .take_while(|c| *c == ' ')
                    .count();
                if spaces < min_spaces as usize {
                    problems.push(problem(
                        comment.line,
                        comment.column,
                        format!("too few spaces before comment: expected {min_spaces}"),
                        "comments",
                        rule,
                    ));
                }
            }

            if rule.opt_bool("require-starting-space", true) {
                let mut hash_count = 0;
                for ch in comment.text.chars() {
                    if ch == '#' {
                        hash_count += 1;
                    } else {
                        break;
                    }
                }
                let rest = comment.text.chars().nth(hash_count);
                if rule.opt_bool("ignore-shebangs", true)
                    && comment.line == 1
                    && comment.column == 1
                    && rest == Some('!')
                {
                    continue;
                }
                if let Some(ch) = rest {
                    if !matches!(ch, ' ' | '\n' | '\r' | '\0') {
                        problems.push(problem(
                            comment.line,
                            comment.column + hash_count,
                            "missing starting space in comment",
                            "comments",
                            rule,
                        ));
                    }
                }
            }
        }
    }

    if active(conf, "comments-indentation", filepath) {
        let rule = conf.rule("comments-indentation").unwrap();
        let mut previous_block_comment_indent = None;
        for comment in comments.iter().filter(|c| !c.inline) {
            let mut prev_indent = previous_content_indent(lines, comment.line).unwrap_or(0);
            let next_indent = next_content_indent(lines, comment.line).unwrap_or(0);
            prev_indent = prev_indent.max(next_indent);
            if let Some(indent) = previous_block_comment_indent {
                prev_indent = indent;
            }
            let indent = comment.column - 1;
            if indent != prev_indent && indent != next_indent {
                problems.push(problem(
                    comment.line,
                    comment.column,
                    "comment not indented like content",
                    "comments-indentation",
                    rule,
                ));
            }
            previous_block_comment_indent = Some(indent);
        }
    }
}

fn previous_content_indent(lines: &[LineInfo<'_>], line_no: usize) -> Option<usize> {
    lines
        .iter()
        .rev()
        .find(|line| {
            line.no < line_no
                && !line.content.trim().is_empty()
                && !line.content.trim_start().starts_with('#')
        })
        .map(|line| line.content.chars().take_while(|c| *c == ' ').count())
}

fn next_content_indent(lines: &[LineInfo<'_>], line_no: usize) -> Option<usize> {
    lines
        .iter()
        .find(|line| {
            line.no > line_no
                && !line.content.trim().is_empty()
                && !line.content.trim_start().starts_with('#')
        })
        .map(|line| line.content.chars().take_while(|c| *c == ' ').count())
}

fn run_token_rules(
    src: &str,
    tokens: &[Tok],
    conf: &Config,
    filepath: Option<&str>,
    problems: &mut Vec<Problem>,
) {
    if tokens.is_empty() {
        return;
    }
    let mut truthy_context = TruthyContext::default();
    let mut quoted_context = QuotedContext::default();
    for i in 0..tokens.len() {
        let prev = i.checked_sub(1).and_then(|idx| tokens.get(idx));
        let tok = &tokens[i];
        let next = tokens.get(i + 1);
        let nextnext = tokens.get(i + 2);

        if active(conf, "document-start", filepath) {
            rule_document_start(tok, prev, conf.rule("document-start").unwrap(), problems);
        }
        if active(conf, "document-end", filepath) {
            rule_document_end(tok, prev, conf.rule("document-end").unwrap(), problems);
        }
        if active(conf, "braces", filepath) {
            rule_flow_delimiters(
                src,
                tok,
                prev,
                next,
                conf.rule("braces").unwrap(),
                "braces",
                problems,
            );
        }
        if active(conf, "brackets", filepath) {
            rule_flow_delimiters(
                src,
                tok,
                prev,
                next,
                conf.rule("brackets").unwrap(),
                "brackets",
                problems,
            );
        }
        if active(conf, "commas", filepath) {
            rule_commas(src, tok, prev, conf.rule("commas").unwrap(), problems);
        }
        if active(conf, "colons", filepath) {
            rule_colons(src, tok, prev, conf.rule("colons").unwrap(), problems);
        }
        if active(conf, "hyphens", filepath) {
            rule_hyphens(src, tok, conf.rule("hyphens").unwrap(), problems);
        }
        if active(conf, "truthy", filepath) {
            rule_truthy(
                tok,
                prev,
                conf.rule("truthy").unwrap(),
                &mut truthy_context,
                problems,
            );
        }
        if active(conf, "octal-values", filepath) {
            rule_octal(tok, prev, conf.rule("octal-values").unwrap(), problems);
        }
        if active(conf, "float-values", filepath) {
            rule_float(tok, prev, conf.rule("float-values").unwrap(), problems);
        }
        if active(conf, "empty-values", filepath) {
            rule_empty_values(tok, next, conf.rule("empty-values").unwrap(), problems);
        }
        if active(conf, "quoted-strings", filepath) {
            rule_quoted_strings(
                src,
                tok,
                prev,
                conf.rule("quoted-strings").unwrap(),
                &mut quoted_context,
                problems,
            );
        }
        let _ = nextnext;
    }

    if active(conf, "anchors", filepath) {
        rule_anchors(tokens, conf.rule("anchors").unwrap(), problems);
    }
    if active(conf, "key-duplicates", filepath) {
        rule_key_duplicates(src, tokens, conf.rule("key-duplicates").unwrap(), problems);
    }
    if active(conf, "key-ordering", filepath) {
        rule_key_ordering(
            src,
            tokens,
            conf,
            conf.rule("key-ordering").unwrap(),
            problems,
        );
    }
}

fn active(conf: &Config, rule_id: &str, filepath: Option<&str>) -> bool {
    conf.rule_enabled(rule_id, filepath)
}

fn problem(
    line: usize,
    column: usize,
    desc: impl Into<String>,
    rule_id: &str,
    rule: &RuleConfig,
) -> Problem {
    Problem::new(line, column, desc, Some(rule_id.to_string()), rule.level)
}

fn rule_document_start(
    tok: &Tok,
    prev: Option<&Tok>,
    rule: &RuleConfig,
    problems: &mut Vec<Problem>,
) {
    if rule.opt_bool("present", true) {
        let prev_requires = prev.is_some_and(|p| {
            matches!(
                p.kind,
                TokenType::StreamStart(_)
                    | TokenType::DocumentEnd
                    | TokenType::VersionDirective(_, _)
                    | TokenType::TagDirective(_, _)
            )
        });
        let token_ok = matches!(
            tok.kind,
            TokenType::DocumentStart
                | TokenType::VersionDirective(_, _)
                | TokenType::TagDirective(_, _)
                | TokenType::StreamEnd
        );
        if prev_requires && !token_ok {
            problems.push(problem(
                tok.line,
                1,
                "missing document start \"---\"",
                "document-start",
                rule,
            ));
        }
    } else if matches!(tok.kind, TokenType::DocumentStart) {
        problems.push(problem(
            tok.line,
            tok.col0 + 1,
            "found forbidden document start \"---\"",
            "document-start",
            rule,
        ));
    }
}

fn rule_document_end(
    tok: &Tok,
    prev: Option<&Tok>,
    rule: &RuleConfig,
    problems: &mut Vec<Problem>,
) {
    if rule.opt_bool("present", true) {
        let prev_is_end_or_stream_start = prev
            .is_some_and(|p| matches!(p.kind, TokenType::DocumentEnd | TokenType::StreamStart(_)));
        let prev_is_directive = prev.is_some_and(|p| {
            matches!(
                p.kind,
                TokenType::VersionDirective(_, _) | TokenType::TagDirective(_, _)
            )
        });
        if matches!(tok.kind, TokenType::StreamEnd) && !prev_is_end_or_stream_start {
            problems.push(problem(
                tok.line.saturating_sub(1).max(1),
                1,
                "missing document end \"...\"",
                "document-end",
                rule,
            ));
        } else if matches!(tok.kind, TokenType::DocumentStart)
            && !(prev_is_end_or_stream_start || prev_is_directive)
        {
            problems.push(problem(
                tok.line,
                1,
                "missing document end \"...\"",
                "document-end",
                rule,
            ));
        }
    } else if matches!(tok.kind, TokenType::DocumentEnd) {
        problems.push(problem(
            tok.line,
            tok.col0 + 1,
            "found forbidden document end \"...\"",
            "document-end",
            rule,
        ));
    }
}

fn rule_flow_delimiters(
    src: &str,
    tok: &Tok,
    prev: Option<&Tok>,
    next: Option<&Tok>,
    rule: &RuleConfig,
    rule_id: &str,
    problems: &mut Vec<Problem>,
) {
    let (open, close, open_char, close_char, noun, inside, empty_inside) = if rule_id == "braces" {
        (
            TokenTypeDiscriminant::FlowMappingStart,
            TokenTypeDiscriminant::FlowMappingEnd,
            '{',
            '}',
            "flow mapping",
            "braces",
            "empty braces",
        )
    } else {
        (
            TokenTypeDiscriminant::FlowSequenceStart,
            TokenTypeDiscriminant::FlowSequenceEnd,
            '[',
            ']',
            "flow sequence",
            "brackets",
            "empty brackets",
        )
    };

    let forbid = rule.opt_str("forbid", "");
    let forbid_bool = rule.opt_bool("forbid", false);
    if tok.kind.disc() == open {
        let empty = next.is_some_and(|n| n.kind.disc() == close)
            || source_flow_is_empty(src, tok.byte, open_char, close_char);
        if forbid_bool || (forbid == "non-empty" && !empty) {
            problems.push(problem(
                tok.line,
                tok.col0 + 2,
                format!("forbidden {noun}"),
                rule_id,
                rule,
            ));
            return;
        }
        let min = if empty && rule.opt_int("min-spaces-inside-empty", -1) != -1 {
            rule.opt_int("min-spaces-inside-empty", -1)
        } else {
            rule.opt_int("min-spaces-inside", 0)
        };
        let max = if empty && rule.opt_int("max-spaces-inside-empty", -1) != -1 {
            rule.opt_int("max-spaces-inside-empty", -1)
        } else {
            rule.opt_int("max-spaces-inside", 0)
        };
        let label = if empty { empty_inside } else { inside };
        check_spaces_after(
            src,
            tok,
            1,
            min,
            max,
            format!("too few spaces inside {label}"),
            format!("too many spaces inside {label}"),
            rule_id,
            rule,
            problems,
        );
    } else if tok.kind.disc() == close {
        if prev.is_some_and(|p| p.kind.disc() == open) {
            return;
        }
        check_spaces_before(
            src,
            tok,
            rule.opt_int("min-spaces-inside", 0),
            rule.opt_int("max-spaces-inside", 0),
            format!("too few spaces inside {inside}"),
            format!("too many spaces inside {inside}"),
            rule_id,
            rule,
            problems,
        );
    }
}

fn rule_commas(
    src: &str,
    tok: &Tok,
    prev: Option<&Tok>,
    rule: &RuleConfig,
    problems: &mut Vec<Problem>,
) {
    if !matches!(tok.kind, TokenType::FlowEntry) {
        return;
    }
    check_comma_spaces_before(src, tok, prev, rule, problems);
    check_spaces_after(
        src,
        tok,
        1,
        rule.opt_int("min-spaces-after", 1),
        rule.opt_int("max-spaces-after", 1),
        "too few spaces after comma",
        "too many spaces after comma",
        "commas",
        rule,
        problems,
    );
}

fn source_has_empty_multiline_flow(src: &str) -> bool {
    src.char_indices().any(|(idx, ch)| match ch {
        '{' => source_flow_is_empty(src, idx, '{', '}') && src[idx..].contains('\n'),
        '[' => source_flow_is_empty(src, idx, '[', ']') && src[idx..].contains('\n'),
        _ => false,
    })
}

fn source_flow_is_empty(src: &str, open_byte: usize, open: char, close: char) -> bool {
    if !src[open_byte..].starts_with(open) {
        return false;
    }
    let mut depth = 0usize;
    for (rel, ch) in src[open_byte..].char_indices() {
        if ch == open {
            depth += 1;
            continue;
        }
        if ch == close {
            depth = depth.saturating_sub(1);
            if depth == 0 {
                let body = &src[open_byte + open.len_utf8()..open_byte + rel];
                return flow_body_is_empty(body);
            }
        }
    }
    false
}

fn flow_body_is_empty(body: &str) -> bool {
    body.lines()
        .all(|line| line.trim().is_empty() || line.trim_start().starts_with('#'))
}

fn check_comma_spaces_before(
    src: &str,
    tok: &Tok,
    prev: Option<&Tok>,
    rule: &RuleConfig,
    problems: &mut Vec<Problem>,
) {
    let max = rule.opt_int("max-spaces-before", 0);
    if max == -1 {
        return;
    }
    let line_start = src[..tok.byte].rfind('\n').map_or(0, |idx| idx + 1);
    let before = &src[line_start..tok.byte];
    let spaces = before.chars().rev().take_while(|c| *c == ' ').count();
    if before.chars().count() == spaces {
        if spaces > max as usize || prev.is_some_and(|p| p.line < tok.line) {
            problems.push(problem(
                tok.line,
                tok.col0.max(1),
                "too many spaces before comma",
                "commas",
                rule,
            ));
        }
    } else {
        check_spaces_before(
            src,
            tok,
            -1,
            max,
            "",
            "too many spaces before comma",
            "commas",
            rule,
            problems,
        );
    }
}

fn rule_colons(
    src: &str,
    tok: &Tok,
    prev: Option<&Tok>,
    rule: &RuleConfig,
    problems: &mut Vec<Problem>,
) {
    if matches!(tok.kind, TokenType::Value) && src[tok.byte..].starts_with(':') {
        if prev.is_some_and(|p| alias_key_colon_is_separated_by_one_space(p, tok)) {
            return;
        }
        check_spaces_before(
            src,
            tok,
            -1,
            rule.opt_int("max-spaces-before", 0),
            "",
            "too many spaces before colon",
            "colons",
            rule,
            problems,
        );
        check_spaces_after(
            src,
            tok,
            1,
            -1,
            rule.opt_int("max-spaces-after", 1),
            "",
            "too many spaces after colon",
            "colons",
            rule,
            problems,
        );
    }
    if matches!(tok.kind, TokenType::Key) && src[tok.byte..].starts_with('?') {
        check_spaces_after(
            src,
            tok,
            1,
            -1,
            rule.opt_int("max-spaces-after", 1),
            "",
            "too many spaces after question mark",
            "colons",
            rule,
            problems,
        );
    }
}

fn alias_key_colon_is_separated_by_one_space(prev: &Tok, tok: &Tok) -> bool {
    let TokenType::Alias(value) = &prev.kind else {
        return false;
    };
    let alias_end = prev.byte + 1 + value.len();
    tok.byte == alias_end + 1
}

fn rule_hyphens(src: &str, tok: &Tok, rule: &RuleConfig, problems: &mut Vec<Problem>) {
    if matches!(tok.kind, TokenType::BlockEntry) {
        let Some(byte) = block_entry_hyphen_byte(src, tok) else {
            return;
        };
        check_spaces_after_at(
            src,
            tok.line,
            line_col0(src, byte),
            byte,
            1,
            -1,
            rule.opt_int("max-spaces-after", 1),
            "",
            "too many spaces after hyphen",
            "hyphens",
            rule,
            problems,
        );
    }
}

fn block_entry_hyphen_byte(src: &str, tok: &Tok) -> Option<usize> {
    let line_start = src[..tok.byte].rfind('\n').map_or(0, |idx| idx + 1);
    src[line_start..tok.byte]
        .rfind('-')
        .map(|idx| line_start + idx)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct TruthyContext {
    yaml_version: (u32, u32),
}

impl Default for TruthyContext {
    fn default() -> Self {
        Self {
            yaml_version: (1, 1),
        }
    }
}

fn rule_truthy(
    tok: &Tok,
    prev: Option<&Tok>,
    rule: &RuleConfig,
    context: &mut TruthyContext,
    problems: &mut Vec<Problem>,
) {
    match tok.kind {
        TokenType::VersionDirective(major, minor) => {
            context.yaml_version = (major, minor);
            return;
        }
        TokenType::DocumentEnd => {
            context.yaml_version = (1, 1);
            return;
        }
        _ => {}
    }
    if prev.is_some_and(|p| matches!(p.kind, TokenType::Tag(_, _))) {
        return;
    }
    if !rule.opt_bool("check-keys", true) && prev.is_some_and(|p| matches!(p.kind, TokenType::Key))
    {
        return;
    }
    let TokenType::Scalar(TScalarStyle::Plain, value) = &tok.kind else {
        return;
    };
    const TRUTHY_1_1: &[&str] = &[
        "YES", "Yes", "yes", "NO", "No", "no", "TRUE", "True", "true", "FALSE", "False", "false",
        "ON", "On", "on", "OFF", "Off", "off",
    ];
    const TRUTHY_1_2: &[&str] = &["TRUE", "True", "true", "FALSE", "False", "false"];
    let allowed = rule.opt_list("allowed-values");
    let truthy = if context.yaml_version == (1, 2) {
        TRUTHY_1_2
    } else {
        TRUTHY_1_1
    };
    if truthy.contains(&value.as_str()) && !allowed.iter().any(|v| v == value) {
        let mut allowed = allowed;
        allowed.sort();
        problems.push(problem(
            tok.line,
            tok.col0 + 1,
            format!("truthy value should be one of [{}]", allowed.join(", ")),
            "truthy",
            rule,
        ));
    }
}

fn rule_octal(tok: &Tok, prev: Option<&Tok>, rule: &RuleConfig, problems: &mut Vec<Problem>) {
    if prev.is_some_and(|p| matches!(p.kind, TokenType::Tag(_, _))) {
        return;
    }
    let TokenType::Scalar(TScalarStyle::Plain, value) = &tok.kind else {
        return;
    };
    let is_octal = |s: &str| s.chars().all(|c| matches!(c, '0'..='7'));
    if rule.opt_bool("forbid-implicit-octal", true)
        && value.len() > 1
        && value.starts_with('0')
        && value.chars().all(|c| c.is_ascii_digit())
        && is_octal(&value[1..])
    {
        problems.push(problem(
            tok.line,
            tok.col0 + value.chars().count() + 1,
            format!("forbidden implicit octal value \"{value}\""),
            "octal-values",
            rule,
        ));
    }
    if rule.opt_bool("forbid-explicit-octal", true)
        && value.len() > 2
        && value.starts_with("0o")
        && is_octal(&value[2..])
    {
        problems.push(problem(
            tok.line,
            tok.col0 + value.chars().count() + 1,
            format!("forbidden explicit octal value \"{value}\""),
            "octal-values",
            rule,
        ));
    }
}

fn rule_float(tok: &Tok, prev: Option<&Tok>, rule: &RuleConfig, problems: &mut Vec<Problem>) {
    if prev.is_some_and(|p| matches!(p.kind, TokenType::Tag(_, _))) {
        return;
    }
    let TokenType::Scalar(TScalarStyle::Plain, value) = &tok.kind else {
        return;
    };
    if rule.opt_bool("forbid-nan", false)
        && Regex::new(r"^(\.nan|\.NaN|\.NAN)$")
            .unwrap()
            .is_match(value)
    {
        problems.push(problem(
            tok.line,
            tok.col0 + 1,
            format!("forbidden not a number value \"{value}\""),
            "float-values",
            rule,
        ));
    }
    if rule.opt_bool("forbid-inf", false)
        && Regex::new(r"^[-+]?(\.inf|\.Inf|\.INF)$")
            .unwrap()
            .is_match(value)
    {
        problems.push(problem(
            tok.line,
            tok.col0 + 1,
            format!("forbidden infinite value \"{value}\""),
            "float-values",
            rule,
        ));
    }
    if rule.opt_bool("forbid-scientific-notation", false)
        && Regex::new(r"^[-+]?(\.[0-9]+|[0-9]+(\.[0-9]*)?)([eE][-+]?[0-9]+)$")
            .unwrap()
            .is_match(value)
    {
        problems.push(problem(
            tok.line,
            tok.col0 + 1,
            format!("forbidden scientific notation \"{value}\""),
            "float-values",
            rule,
        ));
    }
    if rule.opt_bool("require-numeral-before-decimal", false)
        && Regex::new(r"^[-+]?(\.[0-9]+)([eE][-+]?[0-9]+)?$")
            .unwrap()
            .is_match(value)
    {
        problems.push(problem(
            tok.line,
            tok.col0 + 1,
            format!("forbidden decimal missing 0 prefix \"{value}\""),
            "float-values",
            rule,
        ));
    }
}

fn rule_empty_values(
    tok: &Tok,
    next: Option<&Tok>,
    rule: &RuleConfig,
    problems: &mut Vec<Problem>,
) {
    let Some(next) = next else {
        return;
    };
    if rule.opt_bool("forbid-in-block-mappings", true)
        && matches!(tok.kind, TokenType::Value)
        && matches!(next.kind, TokenType::Key | TokenType::BlockEnd)
    {
        problems.push(problem(
            tok.line,
            tok.col0 + 2,
            "empty value in block mapping",
            "empty-values",
            rule,
        ));
    }
    if rule.opt_bool("forbid-in-flow-mappings", true)
        && matches!(tok.kind, TokenType::Value)
        && matches!(next.kind, TokenType::FlowEntry | TokenType::FlowMappingEnd)
    {
        problems.push(problem(
            tok.line,
            tok.col0 + 2,
            "empty value in flow mapping",
            "empty-values",
            rule,
        ));
    }
    if rule.opt_bool("forbid-in-block-sequences", true)
        && matches!(tok.kind, TokenType::BlockEntry)
        && matches!(
            next.kind,
            TokenType::Key | TokenType::BlockEnd | TokenType::BlockEntry
        )
    {
        problems.push(problem(
            tok.line,
            tok.col0 + 1,
            "empty value in block sequence",
            "empty-values",
            rule,
        ));
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
struct QuotedContext {
    flow_nest_count: usize,
    consistent_style: Option<TScalarStyle>,
}

fn rule_quoted_strings(
    src: &str,
    tok: &Tok,
    prev: Option<&Tok>,
    rule: &RuleConfig,
    context: &mut QuotedContext,
    problems: &mut Vec<Problem>,
) {
    match tok.kind {
        TokenType::FlowMappingStart | TokenType::FlowSequenceStart => {
            context.flow_nest_count += 1;
            return;
        }
        TokenType::FlowMappingEnd | TokenType::FlowSequenceEnd => {
            context.flow_nest_count = context.flow_nest_count.saturating_sub(1);
            return;
        }
        _ => {}
    }

    let allowed_prev = prev.is_some_and(|p| {
        matches!(
            p.kind,
            TokenType::BlockEntry
                | TokenType::FlowEntry
                | TokenType::FlowSequenceStart
                | TokenType::Tag(_, _)
                | TokenType::Value
                | TokenType::Key
        )
    });
    if !allowed_prev {
        return;
    }

    if prev.is_some_and(|p| matches!(p.kind, TokenType::Tag(_, _))) {
        return;
    }
    let node = if prev.is_some_and(|p| matches!(p.kind, TokenType::Key)) {
        "key"
    } else {
        "value"
    };
    if node == "key" && !rule.opt_bool("check-keys", false) {
        return;
    }
    let TokenType::Scalar(style, value) = &tok.kind else {
        return;
    };
    if matches!(style, TScalarStyle::Folded | TScalarStyle::Literal) {
        return;
    }
    if *style == TScalarStyle::Plain && !plain_scalar_is_string(value) {
        return;
    }

    let quote_type = rule.opt_str("quote-type", "any");
    let required = quoted_required_mode(rule);
    let quote_matches = quote_match(quote_type, *style, context);
    let quoted_quotes_allowed =
        rule.opt_bool("allow-quoted-quotes", false) && has_quoted_quotes(*style, value);
    let raw = scalar_raw(src, tok).unwrap_or_default();

    let mut msg = None;
    match required {
        QuotedRequired::True => {
            if *style == TScalarStyle::Plain || !(quote_matches || quoted_quotes_allowed) {
                msg = Some(format!(
                    "string {node} is not quoted with {quote_type} quotes"
                ));
            }
        }
        QuotedRequired::False => {
            if *style != TScalarStyle::Plain && !(quote_matches || quoted_quotes_allowed) {
                msg = Some(format!(
                    "string {node} is not quoted with {quote_type} quotes"
                ));
            } else if *style == TScalarStyle::Plain
                && regex_list_matches(&rule.opt_list("extra-required"), value)
            {
                msg = Some(format!("string {node} is not quoted"));
            }
        }
        QuotedRequired::OnlyWhenNeeded => {
            if *style != TScalarStyle::Plain
                && plain_scalar_is_string(value)
                && !value.is_empty()
                && !quotes_are_needed(value, *style, &raw, context.flow_nest_count > 0)
            {
                let extra_required = regex_list_matches(&rule.opt_list("extra-required"), value);
                let extra_allowed = regex_list_matches(&rule.opt_list("extra-allowed"), value);
                if !(extra_required || extra_allowed) {
                    msg = Some(format!(
                        "string {node} is redundantly quoted with {quote_type} quotes"
                    ));
                }
            } else if *style != TScalarStyle::Plain && !(quote_matches || quoted_quotes_allowed) {
                msg = Some(format!(
                    "string {node} is not quoted with {quote_type} quotes"
                ));
            } else if *style == TScalarStyle::Plain
                && regex_list_matches(&rule.opt_list("extra-required"), value)
            {
                msg = Some(format!("string {node} is not quoted"));
            }
        }
    }

    if let Some(msg) = msg {
        problems.push(problem(tok.line, tok.col0 + 1, msg, "quoted-strings", rule));
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum QuotedRequired {
    True,
    False,
    OnlyWhenNeeded,
}

fn quoted_required_mode(rule: &RuleConfig) -> QuotedRequired {
    match rule.options.get("required") {
        Some(Opt::Bool(false)) => QuotedRequired::False,
        Some(Opt::Str(value)) if value == "only-when-needed" => QuotedRequired::OnlyWhenNeeded,
        _ => QuotedRequired::True,
    }
}

fn quote_match(quote_type: &str, style: TScalarStyle, context: &mut QuotedContext) -> bool {
    if quote_type == "consistent" && style != TScalarStyle::Plain {
        if context.consistent_style.is_none() {
            context.consistent_style = Some(style);
        }
        return context.consistent_style == Some(style);
    }
    quote_type == "any"
        || (quote_type == "single" && style == TScalarStyle::SingleQuoted)
        || (quote_type == "double" && style == TScalarStyle::DoubleQuoted)
}

fn has_quoted_quotes(style: TScalarStyle, value: &str) -> bool {
    (style == TScalarStyle::SingleQuoted && value.contains('"'))
        || (style == TScalarStyle::DoubleQuoted && value.contains('\''))
}

fn regex_list_matches(patterns: &[String], value: &str) -> bool {
    patterns
        .iter()
        .any(|pattern| Regex::new(pattern).is_ok_and(|re| re.is_match(value)))
}

fn plain_scalar_is_string(value: &str) -> bool {
    if value.is_empty() {
        return true;
    }
    if matches!(
        value,
        "~" | "null"
            | "Null"
            | "NULL"
            | "true"
            | "True"
            | "TRUE"
            | "false"
            | "False"
            | "FALSE"
            | "yes"
            | "Yes"
            | "YES"
            | "no"
            | "No"
            | "NO"
            | "on"
            | "On"
            | "ON"
            | "off"
            | "Off"
            | "OFF"
    ) {
        return false;
    }
    if looks_like_yaml_int(value) || looks_like_yaml_float(value) {
        return false;
    }
    true
}

fn looks_like_yaml_int(value: &str) -> bool {
    Regex::new(
        r"^[-+]?(0b[0-1_]+|0o?[0-7_]+|0[0-7_]+|0|[1-9][0-9_]*|0x[0-9a-fA-F_]+|[1-9][0-9_]*(?::[0-5]?[0-9])+)$",
    )
    .unwrap()
    .is_match(value)
}

fn looks_like_yaml_float(value: &str) -> bool {
    Regex::new(
        r"^[-+]?((([0-9][0-9_]*)?\.[0-9_]*)([eE][-+]?[0-9]+)?|[0-9][0-9_]*(:[0-5]?[0-9])+\.[0-9_]*|(\.inf|\.Inf|\.INF)|(\.nan|\.NaN|\.NAN))$",
    )
    .unwrap()
    .is_match(value)
}

fn quotes_are_needed(value: &str, style: TScalarStyle, raw: &str, in_flow: bool) -> bool {
    if value.is_empty() {
        return true;
    }
    if in_flow
        && value
            .chars()
            .any(|ch| matches!(ch, ',' | '[' | ']' | '{' | '}'))
    {
        return true;
    }
    if value.starts_with("- ")
        || value.starts_with("? ")
        || value.starts_with("@")
        || value.starts_with('`')
        || value.starts_with('%')
        || value.starts_with('[')
        || value.starts_with('{')
        || value.contains(": ")
        || value.contains(" #")
        || value.contains('"')
        || value.contains('\'')
        || value.contains('\n')
    {
        return true;
    }
    if style == TScalarStyle::DoubleQuoted
        && (raw.contains("\\\n")
            || raw.contains("\\\r\n")
            || raw.contains("\\x")
            || raw.contains("\\u")
            || raw.contains("\\U"))
    {
        return true;
    }
    false
}

fn scalar_raw(src: &str, tok: &Tok) -> Option<String> {
    let quote = match tok.kind {
        TokenType::Scalar(TScalarStyle::SingleQuoted, _) => '\'',
        TokenType::Scalar(TScalarStyle::DoubleQuoted, _) => '"',
        _ => return None,
    };
    let mut escaped = false;
    let mut chars = src[tok.byte..].char_indices();
    let (_, first) = chars.next()?;
    if first != quote {
        return None;
    }
    while let Some((idx, ch)) = chars.next() {
        if quote == '"' {
            if escaped {
                escaped = false;
                continue;
            }
            if ch == '\\' {
                escaped = true;
                continue;
            }
        } else if ch == '\'' {
            let next = src[tok.byte + idx + ch.len_utf8()..].chars().next();
            if next == Some('\'') {
                let _ = chars.next();
                continue;
            }
        }
        if ch == quote {
            return Some(src[tok.byte..tok.byte + idx + ch.len_utf8()].to_string());
        }
    }
    None
}

fn rule_anchors(tokens: &[Tok], rule: &RuleConfig, problems: &mut Vec<Problem>) {
    let mut anchors: HashMap<String, (usize, usize, bool)> = HashMap::new();
    for tok in tokens {
        if matches!(
            tok.kind,
            TokenType::StreamStart(_) | TokenType::DocumentStart | TokenType::DocumentEnd
        ) {
            if rule.opt_bool("forbid-unused-anchors", false) {
                for (anchor, (line, col, used)) in anchors.drain() {
                    if !used {
                        problems.push(problem(
                            line,
                            col,
                            format!("found unused anchor \"{anchor}\""),
                            "anchors",
                            rule,
                        ));
                    }
                }
            } else {
                anchors.clear();
            }
        }
        match &tok.kind {
            TokenType::Alias(alias) => {
                if alias.ends_with(':') {
                    continue;
                }
                if rule.opt_bool("forbid-undeclared-aliases", true) && !anchors.contains_key(alias)
                {
                    problems.push(problem(
                        tok.line,
                        tok.col0 + 1,
                        format!("found undeclared alias \"{alias}\""),
                        "anchors",
                        rule,
                    ));
                }
                if let Some(anchor) = anchors.get_mut(alias) {
                    anchor.2 = true;
                }
            }
            TokenType::Anchor(anchor) => {
                if rule.opt_bool("forbid-duplicated-anchors", false) && anchors.contains_key(anchor)
                {
                    problems.push(problem(
                        tok.line,
                        tok.col0 + 1,
                        format!("found duplicated anchor \"{anchor}\""),
                        "anchors",
                        rule,
                    ));
                }
                anchors.insert(anchor.clone(), (tok.line, tok.col0 + 1, false));
            }
            _ => {}
        }
    }
    if rule.opt_bool("forbid-unused-anchors", false) {
        for (anchor, (line, col, used)) in anchors {
            if !used {
                problems.push(problem(
                    line,
                    col,
                    format!("found unused anchor \"{anchor}\""),
                    "anchors",
                    rule,
                ));
            }
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ParentKind {
    Map,
    Seq,
}

fn rule_key_duplicates(src: &str, tokens: &[Tok], rule: &RuleConfig, problems: &mut Vec<Problem>) {
    let mut stack: Vec<(ParentKind, Vec<String>)> = Vec::new();
    for (i, tok) in tokens.iter().enumerate() {
        match tok.kind {
            TokenType::BlockMappingStart | TokenType::FlowMappingStart => {
                stack.push((ParentKind::Map, Vec::new()))
            }
            TokenType::BlockSequenceStart | TokenType::FlowSequenceStart => {
                stack.push((ParentKind::Seq, Vec::new()))
            }
            TokenType::BlockEnd | TokenType::FlowMappingEnd | TokenType::FlowSequenceEnd => {
                stack.pop();
            }
            TokenType::Key => {
                if let Some((ParentKind::Map, keys)) = stack.last_mut() {
                    if let Some(Tok {
                        kind: TokenType::Scalar(_, key),
                        line,
                        col0,
                        ..
                    }) = tokens.get(i + 1)
                    {
                        if keys.contains(key)
                            && (key != "<<" || rule.opt_bool("forbid-duplicated-merge-keys", false))
                        {
                            let (reported_line, reported_column) =
                                key_scalar_problem_position(src, tokens.get(i), tokens.get(i + 1));
                            problems.push(problem(
                                reported_line.unwrap_or(*line),
                                reported_column.unwrap_or(*col0 + 1),
                                format!("duplication of key \"{key}\" in mapping"),
                                "key-duplicates",
                                rule,
                            ));
                        } else {
                            keys.push(key.clone());
                        }
                    }
                }
            }
            _ => {}
        }
    }
}

fn rule_key_ordering(
    src: &str,
    tokens: &[Tok],
    conf: &Config,
    rule: &RuleConfig,
    problems: &mut Vec<Problem>,
) {
    let ignored: Vec<Regex> = rule
        .opt_list("ignored-keys")
        .into_iter()
        .filter_map(|r| Regex::new(&r).ok())
        .collect();
    let mut stack: Vec<(ParentKind, Vec<String>)> = Vec::new();
    for (i, tok) in tokens.iter().enumerate() {
        match tok.kind {
            TokenType::BlockMappingStart | TokenType::FlowMappingStart => {
                stack.push((ParentKind::Map, Vec::new()))
            }
            TokenType::BlockSequenceStart | TokenType::FlowSequenceStart => {
                stack.push((ParentKind::Seq, Vec::new()))
            }
            TokenType::BlockEnd | TokenType::FlowMappingEnd | TokenType::FlowSequenceEnd => {
                stack.pop();
            }
            TokenType::Key => {
                if let Some((ParentKind::Map, keys)) = stack.last_mut() {
                    if let Some(Tok {
                        kind: TokenType::Scalar(_, key),
                        line,
                        col0,
                        ..
                    }) = tokens.get(i + 1)
                    {
                        if ignored.iter().any(|r| r.is_match(key)) {
                            continue;
                        }
                        let locale = locale_collation_active(conf);
                        if keys.iter().any(|prev| key_before(key, prev, locale)) {
                            let (reported_line, reported_column) =
                                key_scalar_problem_position(src, tokens.get(i), tokens.get(i + 1));
                            problems.push(problem(
                                reported_line.unwrap_or(*line),
                                reported_column.unwrap_or(*col0 + 1),
                                format!("wrong ordering of key \"{key}\" in mapping"),
                                "key-ordering",
                                rule,
                            ));
                        } else {
                            keys.push(key.clone());
                        }
                    }
                }
            }
            _ => {}
        }
    }
}

fn key_scalar_problem_position(
    src: &str,
    key_token: Option<&Tok>,
    scalar_token: Option<&Tok>,
) -> (Option<usize>, Option<usize>) {
    let Some(scalar) = scalar_token else {
        return (None, None);
    };
    if !matches!(
        scalar.kind,
        TokenType::Scalar(TScalarStyle::Folded, _) | TokenType::Scalar(TScalarStyle::Literal, _)
    ) {
        return (None, None);
    }
    let Some(key) = key_token else {
        return (None, None);
    };
    let mut best = None;
    for line in line_infos(&src[..scalar.byte]) {
        if line.no < key.line || line.no > scalar.line {
            continue;
        }
        let Some(question) = line.content.find('?') else {
            continue;
        };
        let indicator = line
            .content
            .char_indices()
            .find(|(idx, ch)| *idx > question && matches!(ch, '>' | '|'));
        if let Some((byte, _)) = indicator {
            best = Some((line.no, line.content[..byte].chars().count() + 1));
        }
    }
    best.map_or((None, None), |(line, col)| (Some(line), Some(col)))
}

fn key_before(key: &str, prev: &str, locale: bool) -> bool {
    if locale {
        return locale_key(key) < locale_key(prev);
    }
    key < prev
}

fn locale_collation_active(conf: &Config) -> bool {
    if conf.locale.is_some() {
        return true;
    }
    for name in ["LC_ALL", "LC_COLLATE"] {
        if let Ok(value) = env::var(name) {
            if !value.is_empty() && value != "C" && value != "POSIX" && value != "C.UTF-8" {
                return true;
            }
        }
    }
    false
}

fn locale_key(value: &str) -> String {
    value
        .chars()
        .flat_map(|ch| locale_fold_char(ch).chars())
        .collect()
}

fn locale_fold_char(ch: char) -> &'static str {
    match ch {
        'A' | 'a' | 'À' | 'Á' | 'Â' | 'Ã' | 'Ä' | 'Å' | 'à' | 'á' | 'â' | 'ã' | 'ä' | 'å' => {
            "a"
        }
        'C' | 'c' | 'Ç' | 'ç' => "c",
        'E' | 'e' | 'È' | 'É' | 'Ê' | 'Ë' | 'è' | 'é' | 'ê' | 'ë' => "e",
        'I' | 'i' | 'Ì' | 'Í' | 'Î' | 'Ï' | 'ì' | 'í' | 'î' | 'ï' => "i",
        'N' | 'n' | 'Ñ' | 'ñ' => "n",
        'O' | 'o' | 'Ò' | 'Ó' | 'Ô' | 'Õ' | 'Ö' | 'Ø' | 'ò' | 'ó' | 'ô' | 'õ' | 'ö' | 'ø' => {
            "o"
        }
        'U' | 'u' | 'Ù' | 'Ú' | 'Û' | 'Ü' | 'ù' | 'ú' | 'û' | 'ü' => "u",
        'Y' | 'y' | 'Ý' | 'Ÿ' | 'ý' | 'ÿ' => "y",
        'Æ' | 'æ' => "ae",
        'Œ' | 'œ' => "oe",
        'ß' => "ss",
        _ => {
            if ch.is_ascii() {
                if ch.is_ascii_uppercase() {
                    match ch {
                        'B' => "b",
                        'D' => "d",
                        'F' => "f",
                        'G' => "g",
                        'H' => "h",
                        'J' => "j",
                        'K' => "k",
                        'L' => "l",
                        'M' => "m",
                        'P' => "p",
                        'Q' => "q",
                        'R' => "r",
                        'S' => "s",
                        'T' => "t",
                        'V' => "v",
                        'W' => "w",
                        'X' => "x",
                        'Z' => "z",
                        _ => "",
                    }
                } else {
                    match ch {
                        'b' => "b",
                        'd' => "d",
                        'f' => "f",
                        'g' => "g",
                        'h' => "h",
                        'j' => "j",
                        'k' => "k",
                        'l' => "l",
                        'm' => "m",
                        'p' => "p",
                        'q' => "q",
                        'r' => "r",
                        's' => "s",
                        't' => "t",
                        'v' => "v",
                        'w' => "w",
                        'x' => "x",
                        'z' => "z",
                        '-' => "-",
                        '_' => "_",
                        '0' => "0",
                        '1' => "1",
                        '2' => "2",
                        '3' => "3",
                        '4' => "4",
                        '5' => "5",
                        '6' => "6",
                        '7' => "7",
                        '8' => "8",
                        '9' => "9",
                        _ => "",
                    }
                }
            } else {
                ""
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn check_spaces_after(
    src: &str,
    tok: &Tok,
    token_chars: usize,
    min: i64,
    max: i64,
    min_desc: impl Into<String>,
    max_desc: impl Into<String>,
    rule_id: &str,
    rule: &RuleConfig,
    problems: &mut Vec<Problem>,
) {
    check_spaces_after_at(
        src,
        tok.line,
        tok.col0,
        tok.byte,
        token_chars,
        min,
        max,
        min_desc,
        max_desc,
        rule_id,
        rule,
        problems,
    );
}

#[allow(clippy::too_many_arguments)]
fn check_spaces_after_at(
    src: &str,
    line: usize,
    col0: usize,
    byte: usize,
    token_chars: usize,
    min: i64,
    max: i64,
    min_desc: impl Into<String>,
    max_desc: impl Into<String>,
    rule_id: &str,
    rule: &RuleConfig,
    problems: &mut Vec<Problem>,
) {
    let after = advance_chars(src, byte, token_chars);
    let Some(rest) = src.get(after..) else {
        return;
    };
    if rest.starts_with('\n') || rest.starts_with("\r\n") || rest.is_empty() {
        return;
    }
    let spaces = rest.chars().take_while(|c| *c == ' ').count();
    let after_spaces = advance_chars(rest, 0, spaces);
    if rest[after_spaces..].starts_with('\n')
        || rest[after_spaces..].starts_with("\r\n")
        || rest[after_spaces..].starts_with('#')
        || rest[after_spaces..].is_empty()
    {
        return;
    }
    if max != -1 && spaces > max as usize {
        problems.push(problem(
            line,
            col0 + token_chars + spaces,
            max_desc,
            rule_id,
            rule,
        ));
    } else if min != -1 && spaces < min as usize {
        problems.push(problem(
            line,
            col0 + token_chars + spaces + 1,
            min_desc,
            rule_id,
            rule,
        ));
    }
}

fn line_col0(src: &str, byte: usize) -> usize {
    let line_start = src[..byte].rfind('\n').map_or(0, |idx| idx + 1);
    src[line_start..byte].chars().count()
}

#[allow(clippy::too_many_arguments)]
fn check_spaces_before(
    src: &str,
    tok: &Tok,
    min: i64,
    max: i64,
    min_desc: impl Into<String>,
    max_desc: impl Into<String>,
    rule_id: &str,
    rule: &RuleConfig,
    problems: &mut Vec<Problem>,
) {
    let line_start = src[..tok.byte].rfind('\n').map_or(0, |idx| idx + 1);
    let before = &src[line_start..tok.byte];
    if before.is_empty() {
        return;
    }
    let spaces = before.chars().rev().take_while(|c| *c == ' ').count();
    if spaces == before.chars().count() {
        return;
    }
    if max != -1 && spaces > max as usize {
        problems.push(problem(tok.line, tok.col0, max_desc, rule_id, rule));
    } else if min != -1 && spaces < min as usize {
        problems.push(problem(tok.line, tok.col0 + 1, min_desc, rule_id, rule));
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum TokenTypeDiscriminant {
    FlowMappingStart,
    FlowMappingEnd,
    FlowSequenceStart,
    FlowSequenceEnd,
    Other,
}

trait TokenDisc {
    fn disc(&self) -> TokenTypeDiscriminant;
}

impl TokenDisc for TokenType {
    fn disc(&self) -> TokenTypeDiscriminant {
        match self {
            TokenType::FlowMappingStart => TokenTypeDiscriminant::FlowMappingStart,
            TokenType::FlowMappingEnd => TokenTypeDiscriminant::FlowMappingEnd,
            TokenType::FlowSequenceStart => TokenTypeDiscriminant::FlowSequenceStart,
            TokenType::FlowSequenceEnd => TokenTypeDiscriminant::FlowSequenceEnd,
            _ => TokenTypeDiscriminant::Other,
        }
    }
}

fn apply_directives(
    mut problems: Vec<Problem>,
    comments: &[CommentInfo],
    conf: &Config,
    filepath: Option<&str>,
) -> Vec<Problem> {
    problems.sort_by_key(|p| (p.line, p.column));
    let mut by_line: HashMap<usize, Vec<Problem>> = HashMap::new();
    let mut max_line = 0;
    for problem in problems {
        max_line = max_line.max(problem.line);
        by_line.entry(problem.line).or_default().push(problem);
    }
    for comment in comments {
        max_line = max_line.max(comment.line);
    }

    let all_rules = conf.enabled_rule_ids(filepath);
    let mut disabled: HashSet<String> = HashSet::new();
    let mut disable_next: HashSet<String> = HashSet::new();
    let mut out = Vec::new();

    for line in 1..=max_line {
        let mut disabled_for_line = std::mem::take(&mut disable_next);
        for comment in comments.iter().filter(|c| c.line == line) {
            if let Some(rules) = parse_directive(&comment.text, "disable") {
                if rules.is_empty() {
                    disabled.extend(all_rules.iter().cloned());
                } else {
                    disabled.extend(rules.into_iter().filter(|r| all_rules.contains(r)));
                }
            } else if let Some(rules) = parse_directive(&comment.text, "enable") {
                if rules.is_empty() {
                    disabled.clear();
                } else {
                    for rule in rules {
                        disabled.remove(&rule);
                    }
                }
            }

            if let Some(rules) = parse_directive(&comment.text, "disable-line") {
                let target = if comment.inline {
                    &mut disabled_for_line
                } else {
                    &mut disable_next
                };
                if rules.is_empty() {
                    target.extend(all_rules.iter().cloned());
                } else {
                    target.extend(rules.into_iter().filter(|r| all_rules.contains(r)));
                }
            }
        }

        if let Some(mut line_problems) = by_line.remove(&line) {
            for problem in line_problems.drain(..) {
                if let Some(rule) = &problem.rule {
                    if disabled.contains(rule) || disabled_for_line.contains(rule) {
                        continue;
                    }
                }
                out.push(problem);
            }
        }
    }
    out
}

fn parse_directive(text: &str, keyword: &str) -> Option<Vec<String>> {
    let trimmed = text.trim_end();
    let prefix = format!("# yamllint {keyword}");
    if !trimmed.starts_with(&prefix) {
        return None;
    }
    let rest = trimmed[prefix.len()..].trim();
    if rest.is_empty() {
        return Some(Vec::new());
    }
    let mut rules = Vec::new();
    for part in rest.split_whitespace() {
        let rule = part.strip_prefix("rule:")?;
        rules.push(rule.to_string());
    }
    Some(rules)
}

fn byte_for_line_col(src: &str, line: usize, col0: usize) -> usize {
    let mut current_line = 1;
    let mut line_start = 0;
    for (idx, ch) in src.char_indices() {
        if current_line == line {
            line_start = idx;
            break;
        }
        if ch == '\n' {
            current_line += 1;
            line_start = idx + 1;
        }
    }
    if current_line != line {
        return src.len();
    }
    src[line_start..]
        .char_indices()
        .nth(col0)
        .map_or(src.len(), |(idx, _)| line_start + idx)
}

fn advance_chars(src: &str, byte: usize, chars: usize) -> usize {
    src[byte..]
        .char_indices()
        .nth(chars)
        .map_or(src.len(), |(idx, _)| byte + idx)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lint(source: &str) -> Vec<Problem> {
        let conf = Config::default_config().unwrap();
        run_lint(source.as_bytes(), &conf, None)
    }

    #[test]
    fn detects_default_line_rules() {
        let problems = lint("---\nkey: value \n");
        assert!(problems
            .iter()
            .any(|p| p.rule.as_deref() == Some("trailing-spaces")));
    }

    #[test]
    fn detects_truthy_and_duplicate_keys() {
        let problems = lint("---\nyes: 1\nyes: 2\n");
        assert!(problems.iter().any(|p| p.rule.as_deref() == Some("truthy")));
        assert!(problems
            .iter()
            .any(|p| p.rule.as_deref() == Some("key-duplicates")));
    }

    #[test]
    fn supports_disable_line_directive() {
        let problems = lint("---\nyes: 1  # yamllint disable-line rule:truthy\n");
        assert!(!problems.iter().any(|p| p.rule.as_deref() == Some("truthy")));
    }

    #[test]
    fn supports_config_data() {
        let conf = Config::from_source("extends: default\nrules:\n  line-length: {max: 5}\n", None)
            .unwrap();
        let problems = run_lint(b"---\nabcde f\n", &conf, None);
        assert!(problems
            .iter()
            .any(|p| p.rule.as_deref() == Some("line-length")));
    }
}
