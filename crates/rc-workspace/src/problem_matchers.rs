//! Extension-contributed named problem matchers and named problem patterns.
//!
//! The JSON shapes follow the VSCode `contributes.problemPatterns` and
//! `contributes.problemMatchers` extension points. Named definitions are
//! resolved before tasks reach the runner so the runtime only needs concrete
//! `TaskProblemMatcher` values.

use std::collections::BTreeMap;

use serde_json::{Map, Value};

use super::tasks::{
    parse_file_location, parse_matcher_background, parse_matcher_patterns_value,
    parse_matcher_severity, BaseProblemMatcher, CustomProblemMatcher, ProblemPattern, TaskError,
    TaskProblemMatcher,
};

#[derive(Debug, Clone, PartialEq, Eq)]
enum RegisteredMatcher {
    Custom(Box<CustomProblemMatcher>),
    Base(Box<BaseProblemMatcher>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct RegisteredMatcherEntry {
    label: Option<String>,
    matcher: RegisteredMatcher,
}

/// Registry of built-in and extension-contributed named problem matchers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProblemMatcherRegistry {
    patterns: BTreeMap<String, Vec<ProblemPattern>>,
    definitions: BTreeMap<String, RegisteredMatcherEntry>,
}

impl Default for ProblemMatcherRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl ProblemMatcherRegistry {
    /// Create a registry containing the built-in named problem patterns. The
    /// four built-in task matchers (`$rustc`, `$gcc`, `$tsc`, `$msCompile`)
    /// remain directly resolvable even when no extension contributes them.
    pub fn new() -> Self {
        let mut patterns = BTreeMap::new();
        patterns.insert("gcc".into(), gcc_patterns());
        patterns.insert("msCompile".into(), ms_compile_patterns());
        patterns.insert("tsc".into(), tsc_patterns());
        Self {
            patterns,
            definitions: BTreeMap::new(),
        }
    }

    /// Parse extension contributions into a registry.
    ///
    /// Pattern contributions are registered first so a matcher may reference
    /// a pattern from another extension regardless of load order. Invalid
    /// patterns or matchers are reported in `failures` and do not prevent
    /// unrelated definitions from being used.
    pub fn from_contributions(
        pattern_contributions: &[(String, Value)],
        matcher_contributions: &[(String, Value)],
    ) -> ProblemMatcherRegistration {
        let mut registry = Self::new();
        let mut failures = Vec::new();
        let mut accepted_patterns = 0usize;
        let mut origins = BTreeMap::new();

        for (origin, value) in pattern_contributions {
            match parse_named_pattern(value) {
                Ok((name, patterns)) => {
                    registry.patterns.insert(name, patterns);
                    accepted_patterns += 1;
                }
                Err(message) => failures.push(format!(
                    "problemPattern contribution from `{origin}`: {message}"
                )),
            }
        }

        let mut accepted_matchers = 0usize;
        for (origin, value) in matcher_contributions {
            match parse_named_matcher(value, &registry) {
                Ok((name, label, matcher)) => {
                    origins.insert(name.clone(), origin.clone());
                    registry
                        .definitions
                        .insert(name, RegisteredMatcherEntry { label, matcher });
                    accepted_matchers += 1;
                }
                Err(message) => failures.push(format!(
                    "problemMatcher contribution from `{origin}`: {message}"
                )),
            }
        }

        let names: Vec<String> = registry.definitions.keys().cloned().collect();
        let mut invalid = Vec::new();
        for name in names {
            let mut stack = Vec::new();
            if let Err(message) = resolve_named_inner(&registry.definitions, &name, &mut stack) {
                let origin = origins
                    .get(&name)
                    .map(|origin| format!(" ({origin})"))
                    .unwrap_or_default();
                let description = format!("problemMatcher `{name}`{origin}: {message}");
                invalid.push((name, description));
            }
        }
        for (name, message) in invalid {
            registry.definitions.remove(&name);
            failures.push(message);
        }

        ProblemMatcherRegistration {
            registry,
            accepted_patterns,
            accepted_matchers,
            failures,
        }
    }

    /// Number of named matcher definitions currently registered.
    pub fn len(&self) -> usize {
        self.definitions.len()
    }

    /// Whether no extension-contributed or otherwise named matchers exist.
    pub fn is_empty(&self) -> bool {
        self.definitions.is_empty()
    }

    /// Whether a named matcher (without or with its leading `$`) is registered.
    pub fn has_named_matcher(&self, reference: &str) -> bool {
        let name = reference.strip_prefix('$').unwrap_or(reference);
        self.definitions.contains_key(name)
    }

    /// Human-readable label contributed for a named matcher, when present.
    pub fn matcher_label(&self, reference: &str) -> Option<&str> {
        let name = reference.strip_prefix('$').unwrap_or(reference);
        self.definitions
            .get(name)
            .and_then(|entry| entry.label.as_deref())
    }

    /// Validate and normalize a `base` reference for an inline matcher object.
    pub fn validate_base_reference(&self, raw: &str) -> Result<String, TaskError> {
        let name = raw
            .strip_prefix('$')
            .filter(|name| !name.is_empty())
            .ok_or_else(|| {
                TaskError::Invalid(format!(
                    "base `{raw}` must be a $-prefixed matcher reference"
                ))
            })?;
        if self.definitions.contains_key(name) {
            return Ok(format!("${name}"));
        }
        if let Some(builtin) = builtin_matcher_reference(name) {
            return Ok(builtin.to_string());
        }
        Err(TaskError::Invalid(format!(
            "unsupported base `{raw}`; expected $rustc/$gcc/$tsc/$msCompile or a contributed problemMatcher"
        )))
    }

    /// Resolve a task string entry such as `$demo-lint`.
    pub fn resolve_task_reference(&self, reference: &str) -> Result<TaskProblemMatcher, TaskError> {
        let Some(name) = reference.strip_prefix('$').filter(|name| !name.is_empty()) else {
            return Err(TaskError::Invalid(format!(
                "problem matcher `{reference}` must be a $-prefixed reference"
            )));
        };
        if self.definitions.contains_key(name) {
            let mut stack = Vec::new();
            return resolve_named_inner(&self.definitions, name, &mut stack)
                .map_err(TaskError::Invalid);
        }
        if let Some(builtin) = builtin_matcher_reference(name) {
            return Ok(TaskProblemMatcher::Builtin(builtin.to_string()));
        }
        Err(TaskError::Invalid(format!(
            "unknown problem matcher `{reference}`; expected a built-in $rustc/$gcc/$tsc/$msCompile or a contributed problemMatcher"
        )))
    }

    /// Resolve an inline matcher that has a `base` reference to a contributed
    /// matcher, flattening base chains and applying overrides.
    pub fn resolve_matcher_definition(
        &self,
        matcher: TaskProblemMatcher,
    ) -> Result<TaskProblemMatcher, TaskError> {
        let TaskProblemMatcher::Base(base) = matcher else {
            return Ok(matcher);
        };
        let base_name = base
            .base
            .strip_prefix('$')
            .filter(|name| !name.is_empty())
            .ok_or_else(|| {
                TaskError::Invalid(format!(
                    "base `{}` must be a $-prefixed matcher reference",
                    base.base
                ))
            })?;
        if let Some(builtin) = builtin_matcher_reference(base_name) {
            let mut normalized = *base;
            normalized.base = builtin.to_string();
            return Ok(TaskProblemMatcher::Base(Box::new(normalized)));
        }
        if !self.definitions.contains_key(base_name) {
            return Err(TaskError::Invalid(format!(
                "unknown base problem matcher `${base_name}`"
            )));
        }
        let mut stack = Vec::new();
        let resolved = resolve_named_inner(&self.definitions, base_name, &mut stack)
            .map_err(TaskError::Invalid)?;
        apply_overrides(resolved, &base).map_err(TaskError::Invalid)
    }

    /// Resolve `$name` used by a `pattern` property.
    pub fn resolve_pattern_reference(
        &self,
        reference: &str,
    ) -> Result<Vec<ProblemPattern>, TaskError> {
        let Some(name) = reference.strip_prefix('$').filter(|name| !name.is_empty()) else {
            return Err(TaskError::Invalid(format!(
                "named problem pattern `{reference}` must use a $-prefixed reference"
            )));
        };
        if let Some(patterns) = self.patterns.get(name) {
            return Ok(patterns.clone());
        }
        if let Some((_, patterns)) = self.patterns.iter().find(|(key, _)| {
            builtin_matcher_reference(key).is_some() && key.eq_ignore_ascii_case(name)
        }) {
            return Ok(patterns.clone());
        }
        Err(TaskError::Invalid(format!(
            "unknown named problem pattern `{reference}`"
        )))
    }
}

/// Result of loading extension problem matcher contributions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProblemMatcherRegistration {
    pub registry: ProblemMatcherRegistry,
    /// Number of pattern contributions that parsed successfully.
    pub accepted_patterns: usize,
    /// Number of matcher contributions that parsed successfully before
    /// duplicate names replaced earlier contributions.
    pub accepted_matchers: usize,
    pub failures: Vec<String>,
}

fn builtin_matcher_reference(name: &str) -> Option<&'static str> {
    match name.to_ascii_lowercase().as_str() {
        "rustc" => Some("$rustc"),
        "gcc" => Some("$gcc"),
        "tsc" => Some("$tsc"),
        "mscompile" => Some("$mscompile"),
        _ => None,
    }
}

fn resolve_named_inner(
    definitions: &BTreeMap<String, RegisteredMatcherEntry>,
    name: &str,
    stack: &mut Vec<String>,
) -> Result<TaskProblemMatcher, String> {
    if let Some(position) = stack.iter().position(|entry| entry == name) {
        let mut cycle = stack[position..].to_vec();
        cycle.push(name.to_string());
        return Err(format!(
            "problem matcher base cycle: {}",
            cycle
                .iter()
                .map(|part| format!("${part}"))
                .collect::<Vec<_>>()
                .join(" -> ")
        ));
    }
    let Some(definition) = definitions.get(name) else {
        return Err(format!("unknown base problem matcher `${name}`"));
    };
    stack.push(name.to_string());
    let result = (|| match &definition.matcher {
        RegisteredMatcher::Custom(custom) => Ok(TaskProblemMatcher::Custom(custom.clone())),
        RegisteredMatcher::Base(base) => {
            let base_name = base
                .base
                .strip_prefix('$')
                .filter(|name| !name.is_empty())
                .ok_or_else(|| {
                    format!(
                        "base `{}` must be a $-prefixed matcher reference",
                        base.base
                    )
                })?;
            let resolved = if definitions.contains_key(base_name) {
                resolve_named_inner(definitions, base_name, stack)?
            } else if let Some(builtin) = builtin_matcher_reference(base_name) {
                TaskProblemMatcher::Builtin(builtin.to_string())
            } else {
                return Err(format!("unknown base problem matcher `${base_name}`"));
            };
            apply_overrides(resolved, base)
        }
    })();
    stack.pop();
    result
}

fn apply_overrides(
    base: TaskProblemMatcher,
    overrides: &BaseProblemMatcher,
) -> Result<TaskProblemMatcher, String> {
    match base {
        TaskProblemMatcher::Builtin(name) => {
            Ok(TaskProblemMatcher::Base(Box::new(BaseProblemMatcher {
                base: name,
                owner: overrides.owner.clone(),
                source: overrides.source.clone(),
                severity: overrides.severity.clone(),
                file_location: overrides.file_location.clone(),
                patterns: overrides.patterns.clone(),
                background: overrides.background.clone(),
            })))
        }
        TaskProblemMatcher::Base(existing) => {
            Ok(TaskProblemMatcher::Base(Box::new(BaseProblemMatcher {
                base: existing.base.clone(),
                owner: overrides.owner.clone().or_else(|| existing.owner.clone()),
                source: overrides.source.clone().or_else(|| existing.source.clone()),
                severity: overrides
                    .severity
                    .clone()
                    .or_else(|| existing.severity.clone()),
                file_location: overrides
                    .file_location
                    .clone()
                    .or_else(|| existing.file_location.clone()),
                patterns: overrides
                    .patterns
                    .clone()
                    .or_else(|| existing.patterns.clone()),
                background: overrides
                    .background
                    .clone()
                    .or_else(|| existing.background.clone()),
            })))
        }
        TaskProblemMatcher::Custom(mut custom) => {
            if let Some(owner) = &overrides.owner {
                custom.owner = owner.clone();
            }
            if let Some(source) = &overrides.source {
                custom.source = Some(source.clone());
            }
            if let Some(severity) = &overrides.severity {
                custom.severity = Some(severity.clone());
            }
            if let Some(file_location) = &overrides.file_location {
                custom.file_location = file_location.clone();
            }
            if let Some(patterns) = &overrides.patterns {
                custom.patterns = patterns.clone();
            }
            if let Some(background) = &overrides.background {
                custom.background = Some(background.clone());
            }
            Ok(TaskProblemMatcher::Custom(custom))
        }
    }
}

fn parse_named_pattern(value: &Value) -> Result<(String, Vec<ProblemPattern>), String> {
    let map = value
        .as_object()
        .ok_or_else(|| "problemPattern contribution must be an object".to_string())?;
    let name = parse_contribution_name(map, "problemPattern")?;
    let location = format!("problemPattern `{name}`");
    let parsed = if map.contains_key("patterns") {
        let patterns = map
            .get("patterns")
            .ok_or_else(|| format!("{location}.patterns is required"))?;
        parse_matcher_patterns_value(patterns, &format!("{location}.patterns"), None)
    } else {
        parse_matcher_patterns_value(&Value::Object(map.clone()), &location, None)
    };
    parsed
        .map(|patterns| (name, patterns))
        .map_err(task_error_message)
}

fn parse_named_matcher(
    value: &Value,
    registry: &ProblemMatcherRegistry,
) -> Result<(String, Option<String>, RegisteredMatcher), String> {
    let map = value
        .as_object()
        .ok_or_else(|| "problemMatcher contribution must be an object".to_string())?;
    let name = parse_contribution_name(map, "problemMatcher")?;
    let location = format!("problemMatcher `{name}`");
    let label = map
        .get("label")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|label| !label.is_empty())
        .map(str::to_string);
    let source = map
        .get("source")
        .and_then(Value::as_str)
        .map(str::to_string);
    let explicit_owner = map
        .get("owner")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|owner| !owner.is_empty())
        .map(str::to_string);
    let severity = parse_matcher_severity(map, &location).map_err(task_error_message)?;
    let file_location = map
        .get("fileLocation")
        .filter(|value| !value.is_null())
        .map(|value| {
            parse_file_location(Some(value)).map_err(|error| format!("{location}: {error}"))
        })
        .transpose()?;
    let pattern_location = format!("{location}.pattern");
    let patterns = map
        .get("pattern")
        .filter(|value| !value.is_null())
        .map(|value| {
            parse_matcher_patterns_value(value, &pattern_location, Some(registry))
                .map_err(task_error_message)
        })
        .transpose()?;
    let background = parse_matcher_background(map, &location).map_err(task_error_message)?;

    if let Some(base_value) = map.get("base").filter(|value| !value.is_null()) {
        let raw = base_value.as_str().map(str::trim).unwrap_or("");
        let base_name = raw
            .strip_prefix('$')
            .filter(|name| !name.is_empty())
            .ok_or_else(|| format!("{location}.base must be a non-empty $-prefixed string"))?;
        return Ok((
            name,
            label,
            RegisteredMatcher::Base(Box::new(BaseProblemMatcher {
                base: format!("${base_name}"),
                owner: explicit_owner,
                source,
                severity,
                file_location,
                patterns,
                background,
            })),
        ));
    }

    let Some(patterns) = patterns else {
        return Err(format!("{location} requires a pattern"));
    };
    let owner = explicit_owner
        .or_else(|| source.clone())
        .unwrap_or_else(|| name.clone());
    Ok((
        name,
        label,
        RegisteredMatcher::Custom(Box::new(CustomProblemMatcher {
            owner,
            source,
            severity,
            file_location: file_location.unwrap_or_default(),
            patterns,
            background,
        })),
    ))
}

fn parse_contribution_name(map: &Map<String, Value>, kind: &str) -> Result<String, String> {
    let name = map
        .get("name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .ok_or_else(|| format!("{kind} contribution requires a non-empty name"))?;
    if name.starts_with('$') {
        return Err(format!(
            "{kind} `{name}` must omit the leading `$`; tasks add it when referencing the definition"
        ));
    }
    Ok(name.to_string())
}

fn task_error_message(error: TaskError) -> String {
    match error {
        TaskError::Invalid(message) => message,
        other => other.to_string(),
    }
}

fn gcc_patterns() -> Vec<ProblemPattern> {
    vec![ProblemPattern {
        regexp: r"(?i)^(?P<file>.+?):(?P<line>\d+):(?P<column>\d+):\s*(?P<severity>fatal error|error|warning|note|info):\s*(?P<message>.+)$".into(),
        file: Some(1),
        line: Some(2),
        column: Some(3),
        severity: Some(4),
        message: Some(5),
        code: None,
        loop_pattern: false,
    }]
}

fn ms_compile_patterns() -> Vec<ProblemPattern> {
    vec![ProblemPattern {
        regexp: r"(?i)^(?P<file>.+?)\((?P<line>\d+)(?:,(?P<column>\d+))?\):\s*(?P<severity>error|warning|fatal error)\s*(?P<code>[A-Z]+\d+)?:?\s*(?P<message>.+)$".into(),
        file: Some(1),
        line: Some(2),
        column: Some(3),
        severity: Some(4),
        message: Some(6),
        code: Some(5),
        loop_pattern: false,
    }]
}

fn tsc_patterns() -> Vec<ProblemPattern> {
    vec![
        ProblemPattern {
            regexp: r"(?i)^(?P<file>.+?)\((?P<line>\d+),(?P<column>\d+)\):\s*(?P<severity>error|warning|message)\s+(?P<code>TS\d+):\s*(?P<message>.+)$".into(),
            file: Some(1),
            line: Some(2),
            column: Some(3),
            severity: Some(4),
            message: Some(6),
            code: Some(5),
            loop_pattern: false,
        },
        ProblemPattern {
            regexp: r"(?i)^(?P<file>.+?):(?P<line>\d+):(?P<column>\d+)\s+-\s+(?P<severity>error|warning)\s+(?P<code>TS\d+):\s*(?P<message>.+)$".into(),
            file: Some(1),
            line: Some(2),
            column: Some(3),
            severity: Some(4),
            message: Some(6),
            code: Some(5),
            loop_pattern: false,
        },
    ]
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::tasks::{parse_tasks_with_registry, ProblemFileLocation};
    use serde_json::json;
    use std::path::Path;

    fn contribution(extension: &str, value: Value) -> (String, Value) {
        (extension.to_string(), value)
    }

    #[test]
    fn resolves_contributed_matcher_pattern_and_inline_base_overrides() {
        let patterns = vec![contribution(
            "demo",
            json!({
                "name": "demo-line",
                "regexp": "^(?P<file>.+?):(?P<line>\\d+):\\s*(?P<message>.+)$",
                "file": 1,
                "line": 2,
                "message": 3
            }),
        )];
        let matchers = vec![contribution(
            "demo",
            json!({
                "name": "demo-lint",
                "label": "Demo lint",
                "owner": "demo",
                "source": "demo",
                "severity": "warning",
                "fileLocation": ["relative", "${workspaceFolder}"],
                "pattern": "$demo-line",
                "background": {
                    "activeOnStart": true,
                    "beginsPattern": "BEGIN",
                    "endsPattern": "READY"
                }
            }),
        )];
        let registration = ProblemMatcherRegistry::from_contributions(&patterns, &matchers);
        assert_eq!(registration.accepted_patterns, 1);
        assert_eq!(registration.accepted_matchers, 1);
        assert!(
            registration.failures.is_empty(),
            "{:?}",
            registration.failures
        );
        assert_eq!(registration.registry.len(), 1);
        assert!(registration.registry.has_named_matcher("$demo-lint"));
        assert_eq!(
            registration.registry.matcher_label("demo-lint"),
            Some("Demo lint")
        );

        let tasks = parse_tasks_with_registry(
            r#"{
              "tasks": [
                {
                  "label": "direct",
                  "command": "lint",
                  "isBackground": true,
                  "problemMatcher": "$demo-lint"
                },
                {
                  "label": "derived",
                  "command": "lint",
                  "isBackground": true,
                  "problemMatcher": {
                    "base": "$demo-lint",
                    "owner": "derived-owner",
                    "severity": "error"
                  }
                }
              ]
            }"#,
            Path::new("tasks.json"),
            &registration.registry,
        )
        .unwrap();
        assert!(tasks[0].waits_for_background_ready());
        let TaskProblemMatcher::Custom(direct) = &tasks[0].problem_matcher[0] else {
            panic!("expected resolved custom matcher");
        };
        assert_eq!(direct.owner, "demo");
        assert_eq!(direct.source.as_deref(), Some("demo"));
        assert_eq!(direct.severity.as_deref(), Some("warning"));
        assert_eq!(
            direct.file_location,
            ProblemFileLocation::Relative(Some("${workspaceFolder}".into()))
        );
        assert_eq!(direct.patterns.len(), 1);
        assert_eq!(direct.patterns[0].file, Some(1));
        assert_eq!(direct.patterns[0].line, Some(2));
        assert_eq!(direct.patterns[0].message, Some(3));
        let background = direct.background.as_ref().unwrap();
        assert!(background.active_on_start);
        assert_eq!(background.begins_pattern.as_deref(), Some("BEGIN"));
        assert_eq!(background.ends_pattern.as_deref(), Some("READY"));

        assert!(tasks[1].waits_for_background_ready());
        let TaskProblemMatcher::Custom(derived) = &tasks[1].problem_matcher[0] else {
            panic!("expected flattened custom matcher");
        };
        assert_eq!(derived.owner, "derived-owner");
        assert_eq!(derived.source.as_deref(), Some("demo"));
        assert_eq!(derived.severity.as_deref(), Some("error"));
        assert_eq!(derived.patterns, direct.patterns);
        assert_eq!(derived.background, direct.background);
    }

    #[test]
    fn flattens_named_base_chains_and_preserves_inherited_fields() {
        let patterns = vec![contribution(
            "demo",
            json!({
                "name": "line",
                "regexp": "^(?P<file>.+?):(?P<line>\\d+):\\s*(?P<message>.+)$",
                "file": 1,
                "line": 2,
                "message": 3
            }),
        )];
        let matchers = vec![
            contribution(
                "demo",
                json!({
                    "name": "gcc-derived",
                    "base": "$gcc",
                    "owner": "gcc-base",
                    "background": {
                        "beginsPattern": "BUILD",
                        "endsPattern": "DONE"
                    }
                }),
            ),
            contribution(
                "demo",
                json!({
                    "name": "gcc-final",
                    "base": "$gcc-derived",
                    "source": "derived-source",
                    "severity": "warning",
                    "pattern": "$line"
                }),
            ),
        ];
        let registration = ProblemMatcherRegistry::from_contributions(&patterns, &matchers);
        assert!(
            registration.failures.is_empty(),
            "{:?}",
            registration.failures
        );
        assert_eq!(registration.registry.len(), 2);

        let tasks = parse_tasks_with_registry(
            r#"{
              "tasks": [
                {
                  "label": "named",
                  "command": "cc",
                  "isBackground": true,
                  "problemMatcher": "$gcc-final"
                },
                {
                  "label": "inline",
                  "command": "cc",
                  "isBackground": true,
                  "problemMatcher": {
                    "base": "$gcc-derived",
                    "owner": "inline-owner"
                  }
                }
              ]
            }"#,
            Path::new("tasks.json"),
            &registration.registry,
        )
        .unwrap();
        assert!(tasks[0].waits_for_background_ready());
        let TaskProblemMatcher::Base(named) = &tasks[0].problem_matcher[0] else {
            panic!("expected flattened builtin-based matcher");
        };
        assert_eq!(named.base, "$gcc");
        assert_eq!(named.owner.as_deref(), Some("gcc-base"));
        assert_eq!(named.source.as_deref(), Some("derived-source"));
        assert_eq!(named.severity.as_deref(), Some("warning"));
        assert_eq!(named.patterns.as_ref().unwrap()[0].message, Some(3));
        let background = named.background.as_ref().unwrap();
        assert_eq!(background.begins_pattern.as_deref(), Some("BUILD"));
        assert_eq!(background.ends_pattern.as_deref(), Some("DONE"));

        let TaskProblemMatcher::Base(inline) = &tasks[1].problem_matcher[0] else {
            panic!("expected inline base matcher");
        };
        assert_eq!(inline.base, "$gcc");
        assert_eq!(inline.owner.as_deref(), Some("inline-owner"));
        assert_eq!(inline.background, named.background);
    }

    #[test]
    fn supports_multiline_named_patterns_and_builtin_pattern_references() {
        let patterns = vec![contribution(
            "multi",
            json!({
                "name": "multi-line",
                "patterns": [
                    { "regexp": "^FILE (.+)$", "file": 1 },
                    { "regexp": "^AT (\\d+): (.+)$", "line": 1, "message": 2, "loop": true }
                ]
            }),
        )];
        let matchers = vec![contribution(
            "multi",
            json!({ "name": "multi", "owner": "multi", "pattern": "$multi-line" }),
        )];
        let registration = ProblemMatcherRegistry::from_contributions(&patterns, &matchers);
        assert!(
            registration.failures.is_empty(),
            "{:?}",
            registration.failures
        );

        let tasks = parse_tasks_with_registry(
            r#"{
              "tasks": [
                { "label": "multi", "command": "tool", "problemMatcher": "$multi" },
                {
                  "label": "builtin-pattern",
                  "command": "tsc",
                  "problemMatcher": {
                    "owner": "custom-tsc",
                    "pattern": "$TSC"
                  }
                },
                {
                  "label": "ms-pattern",
                  "command": "cl",
                  "problemMatcher": {
                    "owner": "custom-ms",
                    "pattern": "$msCompile"
                  }
                }
              ]
            }"#,
            Path::new("tasks.json"),
            &registration.registry,
        )
        .unwrap();
        let TaskProblemMatcher::Custom(multi) = &tasks[0].problem_matcher[0] else {
            panic!("expected named multi-line matcher");
        };
        assert_eq!(multi.patterns.len(), 2);
        assert_eq!(multi.patterns[0].file, Some(1));
        assert!(!multi.patterns[0].loop_pattern);
        assert_eq!(multi.patterns[1].message, Some(2));
        assert!(multi.patterns[1].loop_pattern);

        let TaskProblemMatcher::Custom(tsc) = &tasks[1].problem_matcher[0] else {
            panic!("expected built-in tsc pattern reference");
        };
        assert_eq!(tsc.patterns.len(), 2);
        assert_eq!(tsc.patterns[0].code, Some(5));
        let TaskProblemMatcher::Custom(ms) = &tasks[2].problem_matcher[0] else {
            panic!("expected built-in msCompile pattern reference");
        };
        assert_eq!(ms.patterns[0].severity, Some(4));
        assert_eq!(ms.patterns[0].code, Some(5));
    }

    #[test]
    fn reports_bad_contributions_and_base_cycles_without_dropping_valid_matchers() {
        let patterns = vec![
            contribution(
                "bad",
                json!({ "name": "broken", "regexp": "[", "file": 1, "message": 1 }),
            ),
            contribution(
                "good",
                json!({ "name": "good-pattern", "regexp": "^(.+)$", "file": 1, "message": 1 }),
            ),
        ];
        let matchers = vec![
            contribution(
                "bad",
                json!({ "name": "missing-pattern", "owner": "x", "pattern": "$nope" }),
            ),
            contribution(
                "cycle",
                json!({ "name": "cycle-a", "base": "$cycle-b", "owner": "a" }),
            ),
            contribution(
                "cycle",
                json!({ "name": "cycle-b", "base": "$cycle-a", "owner": "b" }),
            ),
            contribution(
                "bad",
                json!({ "name": "dangling", "base": "$not-there", "owner": "x" }),
            ),
            contribution(
                "bad",
                json!({ "name": "$prefixed", "owner": "x", "pattern": "$good-pattern" }),
            ),
            contribution(
                "good",
                json!({ "name": "good", "owner": "good", "pattern": "$good-pattern" }),
            ),
        ];
        let registration = ProblemMatcherRegistry::from_contributions(&patterns, &matchers);
        assert_eq!(registration.accepted_patterns, 1);
        assert_eq!(registration.accepted_matchers, 4);
        assert_eq!(registration.registry.len(), 1);
        assert!(registration.registry.has_named_matcher("$good"));
        assert!(!registration.registry.has_named_matcher("$cycle-a"));
        assert!(!registration.registry.has_named_matcher("$dangling"));
        let failures = registration.failures.join("\n");
        assert!(
            failures.contains("problemPattern contribution from `bad`"),
            "{failures}"
        );
        assert!(
            failures.contains("unknown named problem pattern `$nope`"),
            "{failures}"
        );
        assert!(
            failures.contains("problem matcher base cycle: $cycle-a -> $cycle-b -> $cycle-a"),
            "{failures}"
        );
        assert!(
            failures.contains("unknown base problem matcher `$not-there`"),
            "{failures}"
        );
        assert!(failures.contains("must omit the leading `$`"), "{failures}");

        let error = parse_tasks_with_registry(
            r#"{"tasks":[{"label":"bad","command":"x","problemMatcher":"$cycle-a"}]}"#,
            Path::new("tasks.json"),
            &registration.registry,
        )
        .unwrap_err();
        assert!(
            matches!(error, TaskError::Invalid(message) if message.contains("unknown problem matcher `$cycle-a`"))
        );

        let tasks = parse_tasks_with_registry(
            r#"{"tasks":[{"label":"good","command":"x","problemMatcher":"$good"}]}"#,
            Path::new("tasks.json"),
            &registration.registry,
        )
        .unwrap();
        assert!(matches!(
            &tasks[0].problem_matcher[0],
            TaskProblemMatcher::Custom(custom) if custom.owner == "good"
        ));
    }

    #[test]
    fn later_matcher_contribution_overrides_same_name() {
        let matchers = vec![
            contribution(
                "first",
                json!({ "name": "lint", "owner": "first", "pattern": "$gcc" }),
            ),
            contribution(
                "second",
                json!({ "name": "lint", "owner": "second", "pattern": "$gcc" }),
            ),
        ];
        let registration = ProblemMatcherRegistry::from_contributions(&[], &matchers);
        assert!(
            registration.failures.is_empty(),
            "{:?}",
            registration.failures
        );
        assert_eq!(registration.accepted_matchers, 2);
        assert_eq!(registration.registry.len(), 1);
        let tasks = parse_tasks_with_registry(
            r#"{"tasks":[{"label":"lint","command":"tool","problemMatcher":"$lint"}]}"#,
            Path::new("tasks.json"),
            &registration.registry,
        )
        .unwrap();
        assert!(matches!(
            &tasks[0].problem_matcher[0],
            TaskProblemMatcher::Custom(custom) if custom.owner == "second"
        ));
    }
}
