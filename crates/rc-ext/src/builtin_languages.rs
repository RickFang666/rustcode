//! Built-in language configurations shipped with RustCode.
//!
//! The tables mirror the editor-relevant subset of VS Code's bundled
//! `language-configuration.json` files at reference commit
//! `5752945b2d8eb4caadb1b01aa3dfd02858643701`, adapted where needed to the
//! safe Rust-regex subset documented in [`crate::language_config`]. Parsing
//! happens once per language group and the resulting `Arc` is reused by the
//! extension host cache and every editor lookup.

use std::sync::{Arc, OnceLock};

use crate::language_config::{parse_language_configuration, LanguageConfigurationContribution};

/// Canonical language ids with built-in defaults. Common aliases are accepted
/// by [`builtin_language_configuration`] but are not listed here.
pub const BUILTIN_LANGUAGE_CONFIGURATION_IDS: &[&str] = &[
    "rust",
    "javascript",
    "javascriptreact",
    "typescript",
    "typescriptreact",
    "json",
    "jsonc",
    "css",
    "html",
    "c",
    "cpp",
    "go",
    "java",
    "python",
    "shell",
    "shellscript",
    "yaml",
    "markdown",
    "toml",
    "xml",
];

const RUST_CONFIG: &str = r##"{
  "comments": {
    "lineComment": "//",
    "blockComment": ["/*", "*/"]
  },
  "brackets": [["{", "}"], ["[", "]"], ["(", ")"]],
  "autoClosingPairs": [
    ["{", "}"],
    ["[", "]"],
    ["(", ")"],
    {"open": "\"", "close": "\"", "notIn": ["string"]}
  ],
  "surroundingPairs": [
    ["{", "}"], ["[", "]"], ["(", ")"],
    ["\"", "\""], ["'", "'"], ["<", ">"]
  ],
  "indentationRules": {
    "increaseIndentPattern": "^.*\\{[^}\"']*$|^.*\\([^\\)\"']*$",
    "decreaseIndentPattern": "^\\s*(?:\\s*/\\*.*\\*/\\s*)*[})]"
  },
  "onEnterRules": [
    {
      "beforeText": "^\\s*//\\s*\\S|\\s//\\s+\\S",
      "afterText": "\\S",
      "action": {"indent": "none", "appendText": "// "}
    }
  ]
}"##;

static RUST_CONFIG_CACHE: OnceLock<Option<Arc<LanguageConfigurationContribution>>> =
    OnceLock::new();

const JAVASCRIPT_TYPESCRIPT_CONFIG: &str = r##"{
  "comments": {
    "lineComment": "//",
    "blockComment": ["/*", "*/"]
  },
  "brackets": [["${", "}"], ["{", "}"], ["[", "]"], ["(", ")"]],
  "autoClosingPairs": [
    {"open": "${", "close": "}"},
    {"open": "{", "close": "}"},
    {"open": "[", "close": "]"},
    {"open": "(", "close": ")"},
    {"open": "'", "close": "'", "notIn": ["string", "comment"]},
    {"open": "\"", "close": "\"", "notIn": ["string"]},
    {"open": "`", "close": "`", "notIn": ["string", "comment"]},
    {"open": "/**", "close": " */", "notIn": ["string"]}
  ],
  "surroundingPairs": [
    ["${", "}"], ["$", ""], ["{", "}"], ["[", "]"], ["(", ")"],
    ["'", "'"], ["\"", "\""], ["`", "`"], ["<", ">"]
  ],
  "wordPattern": "(-?\\d*\\.\\d\\w*)|([\\w$]+)",
  "indentationRules": {
    "increaseIndentPattern": "^.*(?:\\{[^}]*|\\([^)]*|\\[[^\\]]*)$",
    "decreaseIndentPattern": "^\\s*[}\\])].*$",
    "indentNextLinePattern": "^(?:.*=>\\s*|.*\\b(?:if|while|for)\\s*\\(.*\\)\\s*|.*\\belse\\s*)$"
  },
  "onEnterRules": [
    {
      "beforeText": "^\\s*/\\*\\*(?:[^/](?:[^*]|\\*+[^*/])*\\**)?$",
      "afterText": "^\\s*\\*/\\s*$",
      "action": {"indent": "indentOutdent", "appendText": " * "}
    },
    {
      "beforeText": "^\\s*/\\*\\*(?:[^/](?:[^*]|\\*+[^*/])*\\**)?$",
      "action": {"indent": "none", "appendText": " * "}
    },
    {
      "beforeText": "^\\s*\\*\\s",
      "action": {"indent": "none", "appendText": "* "}
    },
    {
      "beforeText": "^\\s*\\*/\\s*$",
      "action": {"indent": "none", "removeText": 1}
    },
    {
      "beforeText": "^\\s*\\*.*\\*/\\s*$",
      "action": {"indent": "none", "removeText": 1}
    },
    {
      "beforeText": "^\\s*//\\s*\\S|\\s//\\s+\\S",
      "afterText": "\\S",
      "action": {"indent": "none", "appendText": "// "}
    }
  ]
}"##;

static JAVASCRIPT_TYPESCRIPT_CONFIG_CACHE: OnceLock<
    Option<Arc<LanguageConfigurationContribution>>,
> = OnceLock::new();

const JSON_CONFIG: &str = r##"{
  "comments": {
    "lineComment": "//",
    "blockComment": ["/*", "*/"]
  },
  "brackets": [["{", "}"], ["[", "]"]],
  "autoClosingPairs": [
    {"open": "{", "close": "}", "notIn": ["string"]},
    {"open": "[", "close": "]", "notIn": ["string"]},
    {"open": "(", "close": ")", "notIn": ["string"]},
    {"open": "'", "close": "'", "notIn": ["string"]},
    {"open": "\"", "close": "\"", "notIn": ["string", "comment"]},
    {"open": "`", "close": "`", "notIn": ["string", "comment"]}
  ],
  "indentationRules": {
    "increaseIndentPattern": "^.*(?:\\{|\\[)\\s*$",
    "decreaseIndentPattern": "^\\s*[}\\],]\\s*$"
  },
  "onEnterRules": [
    {
      "beforeText": "^\\s*//\\s*\\S|\\s//\\s+\\S",
      "afterText": "\\S",
      "action": {"indent": "none", "appendText": "// "}
    }
  ]
}"##;

static JSON_CONFIG_CACHE: OnceLock<Option<Arc<LanguageConfigurationContribution>>> =
    OnceLock::new();

const CSS_CONFIG: &str = r##"{
  "comments": {
    "blockComment": ["/*", "*/"]
  },
  "brackets": [["{", "}"], ["[", "]"], ["(", ")"]],
  "autoClosingPairs": [
    {"open": "{", "close": "}", "notIn": ["string", "comment"]},
    {"open": "[", "close": "]", "notIn": ["string", "comment"]},
    {"open": "(", "close": ")", "notIn": ["string", "comment"]},
    {"open": "\"", "close": "\"", "notIn": ["string", "comment"]},
    {"open": "'", "close": "'", "notIn": ["string", "comment"]}
  ],
  "surroundingPairs": [
    ["{", "}"], ["[", "]"], ["(", ")"], ["\"", "\""], ["'", "'"]
  ],
  "wordPattern": "(?:#?-?\\d*\\.\\d\\w*%?)|(?:[@#.!]?[\\w-]+%?)",
  "indentationRules": {
    "increaseIndentPattern": "^.*\\{[^}]*$",
    "decreaseIndentPattern": "^\\s*\\}"
  }
}"##;

static CSS_CONFIG_CACHE: OnceLock<Option<Arc<LanguageConfigurationContribution>>> = OnceLock::new();

const HTML_CONFIG: &str = r##"{
  "comments": {
    "blockComment": ["<!--", "-->"]
  },
  "brackets": [["<!--", "-->"], ["{", "}"], ["(", ")"]],
  "autoClosingPairs": [
    {"open": "{", "close": "}"},
    {"open": "[", "close": "]"},
    {"open": "(", "close": ")"},
    {"open": "'", "close": "'"},
    {"open": "\"", "close": "\""},
    {"open": "<!--", "close": "-->", "notIn": ["comment", "string"]}
  ],
  "surroundingPairs": [
    ["'", "'"], ["\"", "\""], ["{", "}"], ["[", "]"], ["(", ")"], ["<", ">"]
  ],
  "wordPattern": "(-?\\d*\\.\\d\\w*)|([\\w-]+)",
  "indentationRules": {
    "increaseIndentPattern": "^.*<[A-Za-z][^<>]*(?:>[^<]*)?$|^.*\\{[^}\"']*$",
    "decreaseIndentPattern": "^\\s*(?:</[A-Za-z][-_A-Za-z0-9]*\\b[^>]*>|-->|\\})\\s*$"
  },
  "onEnterRules": [
    {
      "beforeText": "^.*<[A-Za-z][^<>]*>\\s*$",
      "afterText": "^\\s*</[A-Za-z][^<>]*>",
      "action": {"indent": "indentOutdent"}
    },
    {
      "beforeText": "^.*<[A-Za-z][^<>]*>\\s*$",
      "action": {"indent": "indent"}
    }
  ]
}"##;

static HTML_CONFIG_CACHE: OnceLock<Option<Arc<LanguageConfigurationContribution>>> =
    OnceLock::new();

const C_CPP_CONFIG: &str = r##"{
  "comments": {
    "lineComment": "//",
    "blockComment": ["/*", "*/"]
  },
  "brackets": [["{", "}"], ["[", "]"], ["(", ")"]],
  "autoClosingPairs": [
    {"open": "[", "close": "]"},
    {"open": "{", "close": "}"},
    {"open": "(", "close": ")"},
    {"open": "'", "close": "'", "notIn": ["string", "comment"]},
    {"open": "\"", "close": "\"", "notIn": ["string"]},
    {"open": "/*", "close": "*/", "notIn": ["string", "comment"]},
    {"open": "/**", "close": " */", "notIn": ["string"]}
  ],
  "surroundingPairs": [
    ["{", "}"], ["[", "]"], ["(", ")"],
    ["\"", "\""], ["'", "'"], ["<", ">"]
  ],
  "wordPattern": "(-?\\d*\\.\\d\\w*)|([\\w$]+)",
  "indentationRules": {
    "increaseIndentPattern": "^.*(?:\\{[^}]*|\\([^)]*|\\[[^\\]]*)$",
    "decreaseIndentPattern": "^\\s*[}\\])].*$"
  },
  "onEnterRules": [
    {
      "beforeText": "^\\s*//\\s*\\S|\\s//\\s+\\S",
      "afterText": "\\S",
      "action": {"indent": "none", "appendText": "// "}
    }
  ]
}"##;

static C_CPP_CONFIG_CACHE: OnceLock<Option<Arc<LanguageConfigurationContribution>>> =
    OnceLock::new();

const GO_CONFIG: &str = r##"{
  "comments": {
    "lineComment": "//",
    "blockComment": ["/*", "*/"]
  },
  "brackets": [["{", "}"], ["[", "]"], ["(", ")"]],
  "autoClosingPairs": [
    ["{", "}"], ["[", "]"], ["(", ")"],
    {"open": "`", "close": "`", "notIn": ["string"]},
    {"open": "\"", "close": "\"", "notIn": ["string"]},
    {"open": "'", "close": "'", "notIn": ["string", "comment"]}
  ],
  "surroundingPairs": [
    ["{", "}"], ["[", "]"], ["(", ")"],
    ["\"", "\""], ["'", "'"], ["`", "`"]
  ],
  "indentationRules": {
    "increaseIndentPattern": "^.*(?:\\bcase\\b.*:|\\bdefault\\b:|\\{[^}\"'`]*|\\([^)\"'`]*)$",
    "decreaseIndentPattern": "^\\s*[}\\])].*$"
  },
  "onEnterRules": [
    {
      "beforeText": "^\\s*//\\s*\\S|\\s//\\s+\\S",
      "afterText": "\\S",
      "action": {"indent": "none", "appendText": "// "}
    }
  ]
}"##;

static GO_CONFIG_CACHE: OnceLock<Option<Arc<LanguageConfigurationContribution>>> = OnceLock::new();

const JAVA_CONFIG: &str = r##"{
  "comments": {
    "lineComment": "//",
    "blockComment": ["/*", "*/"]
  },
  "brackets": [["{", "}"], ["[", "]"], ["(", ")"]],
  "autoClosingPairs": [
    ["{", "}"],
    ["[", "]"],
    ["(", ")"],
    {"open": "\"", "close": "\"", "notIn": ["string"]},
    {"open": "'", "close": "'", "notIn": ["string"]},
    {"open": "/**", "close": " */", "notIn": ["string"]}
  ],
  "surroundingPairs": [
    ["{", "}"], ["[", "]"], ["(", ")"],
    ["\"", "\""], ["'", "'"], ["<", ">"]
  ],
  "onEnterRules": [
    {
      "beforeText": "^\\s*/\\*\\*(?:[^/](?:[^*]|\\*+[^*/])*\\**)?$",
      "afterText": "^\\s*\\*/\\s*$",
      "action": {"indent": "indentOutdent", "appendText": " * "}
    },
    {
      "beforeText": "^\\s*/\\*\\*(?:[^/](?:[^*]|\\*+[^*/])*\\**)?$",
      "action": {"indent": "none", "appendText": " * "}
    },
    {
      "beforeText": "^\\s*\\*\\s",
      "action": {"indent": "none", "appendText": "* "}
    },
    {
      "beforeText": "^\\s*\\*/\\s*$",
      "action": {"indent": "none", "removeText": 1}
    },
    {
      "beforeText": "^\\s*\\*.*\\*/\\s*$",
      "action": {"indent": "none", "removeText": 1}
    },
    {
      "beforeText": "^\\s*//\\s*\\S|\\s//\\s+\\S",
      "afterText": "\\S",
      "action": {"indent": "none", "appendText": "// "}
    }
  ]
}"##;

static JAVA_CONFIG_CACHE: OnceLock<Option<Arc<LanguageConfigurationContribution>>> =
    OnceLock::new();

const PYTHON_CONFIG: &str = r##"{
  "comments": {
    "lineComment": "#",
    "blockComment": ["\"\"\"", "\"\"\""]
  },
  "brackets": [["{", "}"], ["[", "]"], ["(", ")"]],
  "autoClosingPairs": [
    {"open": "{", "close": "}"},
    {"open": "[", "close": "]"},
    {"open": "(", "close": ")"},
    {"open": "\"", "close": "\"", "notIn": ["string"]},
    {"open": "r\"", "close": "\"", "notIn": ["string", "comment"]},
    {"open": "R\"", "close": "\"", "notIn": ["string", "comment"]},
    {"open": "u\"", "close": "\"", "notIn": ["string", "comment"]},
    {"open": "U\"", "close": "\"", "notIn": ["string", "comment"]},
    {"open": "f\"", "close": "\"", "notIn": ["string", "comment"]},
    {"open": "F\"", "close": "\"", "notIn": ["string", "comment"]},
    {"open": "b\"", "close": "\"", "notIn": ["string", "comment"]},
    {"open": "B\"", "close": "\"", "notIn": ["string", "comment"]},
    {"open": "'", "close": "'", "notIn": ["string", "comment"]},
    {"open": "r'", "close": "'", "notIn": ["string", "comment"]},
    {"open": "R'", "close": "'", "notIn": ["string", "comment"]},
    {"open": "u'", "close": "'", "notIn": ["string", "comment"]},
    {"open": "U'", "close": "'", "notIn": ["string", "comment"]},
    {"open": "f'", "close": "'", "notIn": ["string", "comment"]},
    {"open": "F'", "close": "'", "notIn": ["string", "comment"]},
    {"open": "b'", "close": "'", "notIn": ["string", "comment"]},
    {"open": "B'", "close": "'", "notIn": ["string", "comment"]},
    {"open": "`", "close": "`", "notIn": ["string"]}
  ],
  "surroundingPairs": [
    ["{", "}"], ["[", "]"], ["(", ")"],
    ["\"", "\""], ["'", "'"], ["`", "`"]
  ],
  "onEnterRules": [
    {
      "beforeText": "^\\s*(?:def|class|for|if|elif|else|while|try|with|finally|except|async).*:\\s*$",
      "action": {"indent": "indent"}
    }
  ]
}"##;

static PYTHON_CONFIG_CACHE: OnceLock<Option<Arc<LanguageConfigurationContribution>>> =
    OnceLock::new();

const SHELL_CONFIG: &str = r##"{
  "comments": {
    "lineComment": "#"
  },
  "brackets": [["{", "}"], ["[", "]"], ["(", ")"]],
  "autoClosingPairs": [
    ["{", "}"],
    ["[", "]"],
    ["(", ")"],
    {"open": "\"", "close": "\"", "notIn": ["string"]},
    {"open": "'", "close": "'", "notIn": ["string"]},
    {"open": "`", "close": "`", "notIn": ["string"]}
  ],
  "surroundingPairs": [
    ["{", "}"], ["[", "]"], ["(", ")"],
    ["\"", "\""], ["'", "'"], ["`", "`"]
  ]
}"##;

static SHELL_CONFIG_CACHE: OnceLock<Option<Arc<LanguageConfigurationContribution>>> =
    OnceLock::new();

const YAML_CONFIG: &str = r##"{
  "comments": {
    "lineComment": "#"
  },
  "brackets": [["{", "}"], ["[", "]"], ["(", ")"]],
  "autoClosingPairs": [
    ["{", "}"], ["[", "]"], ["(", ")"], ["\"", "\""], ["'", "'"]
  ],
  "surroundingPairs": [
    ["{", "}"], ["[", "]"], ["(", ")"], ["\"", "\""], ["'", "'"]
  ],
  "indentationRules": {
    "increaseIndentPattern": "^\\s*.*(?::|-)\\s?(?:&\\w+)?(?:\\{[^}\"']*|\\([^)\"']*)?$",
    "decreaseIndentPattern": "^\\s+\\}$"
  }
}"##;

static YAML_CONFIG_CACHE: OnceLock<Option<Arc<LanguageConfigurationContribution>>> =
    OnceLock::new();

const MARKDOWN_CONFIG: &str = r##"{
  "comments": {
    "blockComment": ["<!--", "-->"]
  },
  "brackets": [["{", "}"], ["[", "]"], ["(", ")"]],
  "autoClosingPairs": [
    {"open": "{", "close": "}"},
    {"open": "[", "close": "]"},
    {"open": "(", "close": ")"},
    {"open": "<", "close": ">", "notIn": ["string"]}
  ],
  "surroundingPairs": [
    ["(", ")"], ["[", "]"], ["`", "`"], ["_", "_"], ["*", "*"],
    ["{", "}"], ["'", "'"], ["\"", "\""], ["<", ">"], ["~", "~"], ["$", "$"]
  ]
}"##;

static MARKDOWN_CONFIG_CACHE: OnceLock<Option<Arc<LanguageConfigurationContribution>>> =
    OnceLock::new();

const TOML_CONFIG: &str = r##"{
  "comments": {
    "lineComment": "#"
  },
  "brackets": [["{", "}"], ["[", "]"], ["(", ")"]],
  "autoClosingPairs": [
    ["{", "}"], ["[", "]"], ["(", ")"],
    {"open": "\"", "close": "\"", "notIn": ["string"]},
    {"open": "'", "close": "'", "notIn": ["string"]}
  ],
  "surroundingPairs": [
    ["{", "}"], ["[", "]"], ["(", ")"], ["\"", "\""], ["'", "'"]
  ],
  "indentationRules": {
    "increaseIndentPattern": "^.*(?:\\{|\\[)\\s*$",
    "decreaseIndentPattern": "^\\s*[}\\]]\\s*$"
  },
  "onEnterRules": [
    {
      "beforeText": "^\\s*#\\s*\\S|\\s#\\s+\\S",
      "afterText": "\\S",
      "action": {"indent": "none", "appendText": "# "}
    }
  ]
}"##;

static TOML_CONFIG_CACHE: OnceLock<Option<Arc<LanguageConfigurationContribution>>> =
    OnceLock::new();

const XML_CONFIG: &str = r##"{
  "comments": {
    "blockComment": ["<!--", "-->"]
  },
  "brackets": [["<!--", "-->"], ["<", ">"], ["{", "}"], ["(", ")"]],
  "autoClosingPairs": [
    {"open": "{", "close": "}"},
    {"open": "[", "close": "]"},
    {"open": "(", "close": ")"},
    {"open": "\"", "close": "\"", "notIn": ["string"]},
    {"open": "'", "close": "'", "notIn": ["string"]},
    {"open": "<!--", "close": "-->", "notIn": ["comment", "string"]}
  ],
  "surroundingPairs": [
    ["'", "'"], ["\"", "\""], ["{", "}"], ["[", "]"], ["(", ")"], ["<", ">"]
  ],
  "wordPattern": "(-?\\d*\\.\\d\\w*)|([\\w:-]+)"
}"##;

static XML_CONFIG_CACHE: OnceLock<Option<Arc<LanguageConfigurationContribution>>> = OnceLock::new();

/// Return the cached built-in configuration for a canonical language id or a
/// supported alias. Lookup is allocation-free after the first lowercase ASCII
/// probe for the current call; the compiled regexes and collections are shared.
pub fn builtin_language_configuration(
    language_id: &str,
) -> Option<Arc<LanguageConfigurationContribution>> {
    let language_id = language_id.trim();
    if language_id.is_empty() {
        return None;
    }
    match language_id.to_ascii_lowercase().as_str() {
        "rust" | "rs" => cached(&RUST_CONFIG_CACHE, RUST_CONFIG),
        "javascript" | "javascriptreact" | "js" | "jsx" => cached(
            &JAVASCRIPT_TYPESCRIPT_CONFIG_CACHE,
            JAVASCRIPT_TYPESCRIPT_CONFIG,
        ),
        "typescript" | "typescriptreact" | "ts" | "tsx" => cached(
            &JAVASCRIPT_TYPESCRIPT_CONFIG_CACHE,
            JAVASCRIPT_TYPESCRIPT_CONFIG,
        ),
        "json" | "jsonc" => cached(&JSON_CONFIG_CACHE, JSON_CONFIG),
        "css" => cached(&CSS_CONFIG_CACHE, CSS_CONFIG),
        "html" => cached(&HTML_CONFIG_CACHE, HTML_CONFIG),
        "c" | "cpp" | "cc" | "cxx" => cached(&C_CPP_CONFIG_CACHE, C_CPP_CONFIG),
        "go" => cached(&GO_CONFIG_CACHE, GO_CONFIG),
        "java" => cached(&JAVA_CONFIG_CACHE, JAVA_CONFIG),
        "python" | "py" => cached(&PYTHON_CONFIG_CACHE, PYTHON_CONFIG),
        "shell" | "shellscript" | "sh" | "bash" | "zsh" => {
            cached(&SHELL_CONFIG_CACHE, SHELL_CONFIG)
        }
        "yaml" | "yml" => cached(&YAML_CONFIG_CACHE, YAML_CONFIG),
        "markdown" | "md" => cached(&MARKDOWN_CONFIG_CACHE, MARKDOWN_CONFIG),
        "toml" => cached(&TOML_CONFIG_CACHE, TOML_CONFIG),
        "xml" => cached(&XML_CONFIG_CACHE, XML_CONFIG),
        _ => None,
    }
}

fn cached(
    cell: &'static OnceLock<Option<Arc<LanguageConfigurationContribution>>>,
    json: &str,
) -> Option<Arc<LanguageConfigurationContribution>> {
    cell.get_or_init(|| parse_language_configuration(json).map(Arc::new))
        .clone()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_documented_builtin_language_parses_and_reuses_its_cache() {
        for id in BUILTIN_LANGUAGE_CONFIGURATION_IDS {
            let first = builtin_language_configuration(id)
                .unwrap_or_else(|| panic!("missing built-in language configuration for {id}"));
            let second = builtin_language_configuration(id).expect("cached configuration");
            assert!(Arc::ptr_eq(&first, &second), "cache miss for {id}");
            assert!(
                first.line_comment.is_some()
                    || first.block_comment.is_some()
                    || !first.brackets.is_empty(),
                "empty configuration for {id}"
            );
        }
        assert!(Arc::ptr_eq(
            &builtin_language_configuration("javascript").unwrap(),
            &builtin_language_configuration("typescript").unwrap()
        ));
        assert!(Arc::ptr_eq(
            &builtin_language_configuration("javascriptreact").unwrap(),
            &builtin_language_configuration("typescriptreact").unwrap()
        ));
        assert!(builtin_language_configuration("  Rust  ").is_some());
        assert!(builtin_language_configuration("unknown-language").is_none());
        assert!(builtin_language_configuration(" ").is_none());
    }

    #[test]
    fn rust_and_web_defaults_cover_comments_pairs_and_enter_rules() {
        let rust = builtin_language_configuration("rust").unwrap();
        assert_eq!(rust.line_comment.as_deref(), Some("//"));
        assert_eq!(
            rust.block_comment,
            Some(("/*".to_string(), "*/".to_string()))
        );
        assert!(rust.indentation_rules.is_some());
        assert_eq!(rust.on_enter_rules.len(), 1);
        assert!(!rust.auto_closing_pairs.iter().any(|pair| pair.open == "'"));
        assert!(rust.auto_closing_pairs.iter().any(|pair| {
            pair.open == "\"" && pair.close == "\"" && pair.conditions.not_in_string
        }));

        let javascript = builtin_language_configuration("javascript").unwrap();
        assert!(javascript
            .brackets
            .iter()
            .any(|pair| pair.open == "${" && pair.close == "}"));
        assert!(javascript
            .surrounding_pairs
            .iter()
            .any(|pair| pair.open == "$" && pair.close.is_empty()));
        assert!(javascript.word_pattern.is_some());
        assert!(javascript.indentation_rules.is_some());
        assert_eq!(javascript.on_enter_rules.len(), 6);
        assert!(javascript
            .auto_closing_pairs
            .iter()
            .any(|pair| pair.open == "${" && pair.close == "}"));
        assert!(javascript
            .auto_closing_pairs
            .iter()
            .any(|pair| pair.open == "/**" && pair.close == " */"));

        let json = builtin_language_configuration("json").unwrap();
        assert_eq!(
            json.brackets
                .iter()
                .map(|pair| (pair.open.as_str(), pair.close.as_str()))
                .collect::<Vec<_>>(),
            vec![("{", "}"), ("[", "]")]
        );
        assert!(json.indentation_rules.is_some());

        let html = builtin_language_configuration("html").unwrap();
        assert_eq!(
            html.block_comment,
            Some(("<!--".to_string(), "-->".to_string()))
        );
        assert!(html.line_comment.is_none());
        assert_eq!(html.on_enter_rules.len(), 2);

        let css = builtin_language_configuration("css").unwrap();
        assert!(css.line_comment.is_none());
        assert_eq!(
            css.block_comment,
            Some(("/*".to_string(), "*/".to_string()))
        );
        assert!(css.word_pattern.is_some());
        assert!(css.indentation_rules.is_some());
    }

    #[test]
    fn scripting_and_markup_defaults_are_language_appropriate() {
        let cpp = builtin_language_configuration("cpp").unwrap();
        assert_eq!(cpp.on_enter_rules.len(), 1);
        assert!(cpp.indentation_rules.is_some());
        assert!(cpp
            .auto_closing_pairs
            .iter()
            .any(|pair| pair.open == "/**" && pair.close == " */"));

        let java = builtin_language_configuration("java").unwrap();
        assert_eq!(java.on_enter_rules.len(), 6);
        assert!(java
            .auto_closing_pairs
            .iter()
            .any(|pair| pair.open == "/**"));

        let go = builtin_language_configuration("go").unwrap();
        assert_eq!(go.on_enter_rules.len(), 1);
        assert!(go.indentation_rules.is_some());

        let python = builtin_language_configuration("python").unwrap();
        assert_eq!(python.line_comment.as_deref(), Some("#"));
        assert_eq!(
            python.block_comment,
            Some(("\"\"\"".to_string(), "\"\"\"".to_string()))
        );
        assert_eq!(python.on_enter_rules.len(), 1);
        assert!(python
            .auto_closing_pairs
            .iter()
            .any(|pair| pair.open == "f\"" && pair.close == "\""));

        let shell = builtin_language_configuration("shellscript").unwrap();
        assert_eq!(shell.line_comment.as_deref(), Some("#"));
        assert!(shell.block_comment.is_none());
        assert!(builtin_language_configuration("shell").is_some());

        let yaml = builtin_language_configuration("yaml").unwrap();
        assert_eq!(yaml.line_comment.as_deref(), Some("#"));
        assert!(yaml.indentation_rules.is_some());

        let markdown = builtin_language_configuration("markdown").unwrap();
        assert!(markdown.line_comment.is_none());
        assert!(markdown
            .surrounding_pairs
            .iter()
            .any(|pair| pair.open == "`" && pair.close == "`"));

        let toml = builtin_language_configuration("toml").unwrap();
        assert_eq!(toml.line_comment.as_deref(), Some("#"));
        assert_eq!(toml.on_enter_rules.len(), 1);
        assert!(toml.indentation_rules.is_some());

        let xml = builtin_language_configuration("xml").unwrap();
        assert!(xml
            .brackets
            .iter()
            .any(|pair| pair.open == "<" && pair.close == ">"));
        assert!(xml
            .brackets
            .iter()
            .any(|pair| pair.open == "<!--" && pair.close == "-->"));
    }
}
