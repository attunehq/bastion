//! The one place Bastion parses YAML.
//!
//! Every YAML input (the reviewer registry and its includes, Akari settings, and
//! the fenced verdict block an agent writes) goes through this module, so the
//! accepted dialect is defined once, here. The tests below pin it: a parser
//! upgrade that changes what Bastion accepts fails them, which is the signal the
//! maintenance runbook escalates on.
//!
//! The dialect is YAML 1.2 Core, parsed by `serde-saphyr` (pure safe Rust) with
//! these options:
//!
//! - `strict_booleans`: only `true`/`false` (any case) are booleans. YAML 1.1
//!   spellings (`yes`, `on`, `y`) are rejected for boolean fields and stay strings
//!   everywhere else, including inside untagged enums like a reviewer's `trigger`.
//! - `null_as_string`: an omitted value (`findings:` with nothing after it) reads
//!   as an empty list, map, or string, so a half-written section is not an error.
//! - `reject_unsupported_tags`: an application tag such as `!include` is an error
//!   rather than silently dropped.
//! - `non_finite_float_policy: RejectAlways`: `.inf` and `.nan` are errors, even
//!   under a key Bastion ignores, unless the field is a plain string.
//! - `max_nodes`: a document holds at most [`MAX_NODES`] values. The library's own
//!   default has moved between minor releases, so the limit is set here.
//!
//! The library defaults supply the rest: duplicate mapping keys are an error,
//! merge keys (`<<: *base`) expand, and alias expansion is budgeted.

use std::fmt;

use serde::de::DeserializeOwned;
use serde_saphyr::options::NonFiniteFloatPolicy;
use serde_saphyr::{RenderOptions, UserMessageFormatter};

/// The most values (scalars, lists, and maps) one document may hold, far above
/// any real registry or verdict.
const MAX_NODES: usize = 250_000;

/// A YAML syntax or shape error, rendered for a person to read: the message,
/// the line and column, and a snippet of the offending source.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Error(String);

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Error {}

/// Parse a single YAML document into `T`.
///
/// # Errors
///
/// Returns an error if the text is not valid YAML, holds more than one
/// document, or does not match `T`'s shape.
pub fn from_str<T: DeserializeOwned>(text: &str) -> Result<T, Error> {
    parse(text, None)
}

/// Parse a single YAML document read from `source`, naming it in the error
/// snippet so the location reads as `source:line:column`.
///
/// # Errors
///
/// As [`from_str`].
pub fn from_source_str<T: DeserializeOwned>(text: &str, source: &str) -> Result<T, Error> {
    parse(text, Some(source))
}

fn parse<T: DeserializeOwned>(text: &str, source: Option<&str>) -> Result<T, Error> {
    let options = serde_saphyr::options! {
        strict_booleans: true,
        null_as_string: true,
        reject_unsupported_tags: true,
        non_finite_float_policy: NonFiniteFloatPolicy::RejectAlways,
        budget: serde_saphyr::budget! { max_nodes: MAX_NODES },
    };
    serde_saphyr::from_str_with_options(text, options).map_err(|err| {
        let mut render = RenderOptions::new(&UserMessageFormatter);
        render.source_name = source;
        Error(err.render_with_options(render))
    })
}

/// The accepted dialect, pinned. Each test is one behavior a registry author or
/// an agent's verdict block can depend on; a parser upgrade that changes any of
/// them changes what Bastion accepts and must be escalated, not absorbed.
#[cfg(test)]
mod dialect {
    use std::collections::BTreeMap;
    use std::path::Path;

    use super::{Error, MAX_NODES, from_source_str, from_str};
    use crate::config::Config;
    use crate::reviewer::{PromptFile, PromptSource, Reviewer, Trigger};
    use crate::verdict::{Decision, Verdict};

    /// A minimal valid reviewer with `extra` appended as further fields.
    fn reviewer(extra: &str) -> Result<Reviewer<PromptSource>, Error> {
        from_str(&format!(
            "name: r\ntrigger: [src/**]\nmode: gate\nprompt: p\n{extra}"
        ))
    }

    fn registry(yaml: &str) -> color_eyre::Result<Config> {
        Config::from_yaml(yaml, Path::new("."))
    }

    const ONE_REVIEWER: &str =
        "reviewers:\n  - name: r\n    trigger: [src/**]\n    mode: gate\n    prompt: p\n";

    #[test]
    fn only_true_and_false_are_booleans() {
        for spelling in ["true", "True", "TRUE"] {
            let r = reviewer(&format!("capabilities: {{network: {spelling}}}")).unwrap();
            assert!(r.capabilities.network, "{spelling}");
        }
        // YAML 1.1 spellings are not booleans: a boolean field rejects them.
        for spelling in ["yes", "no", "on", "off", "y", "n", "\"true\""] {
            assert!(
                reviewer(&format!("capabilities: {{network: {spelling}}}")).is_err(),
                "{spelling} must not read as a boolean"
            );
            assert!(registry(&format!("attestations: {spelling}\n{ONE_REVIEWER}")).is_err());
        }
    }

    #[test]
    fn boolean_looking_scalars_stay_strings_in_string_fields() {
        // The "Norway problem": none of these become booleans, including inside
        // the untagged `trigger` and `prompt` enums.
        let r: Reviewer<PromptSource> =
            from_str("name: NO\ntrigger: [y, yes, on, NO]\nmode: gate\nprompt: yes\n").unwrap();
        assert_eq!(r.name, "NO");
        assert_eq!(
            r.trigger,
            Trigger::Paths(vec!["y".into(), "yes".into(), "on".into(), "NO".into()])
        );
        assert_eq!(r.prompt, PromptSource::Inline("yes".into()));
    }

    #[test]
    fn number_looking_scalars_stay_strings_in_string_fields() {
        let r = reviewer("backend: codex\nmodel: 4.5\nenv:\n  DEBUG: 1\n  RATIO: 0.5\n  OCT: 0755\n  VERBOSE: true\n")
            .unwrap();
        assert_eq!(r.model.unwrap().as_str(), "4.5");
        let env: BTreeMap<&str, &str> = r
            .env
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .collect();
        assert_eq!(
            env,
            BTreeMap::from([
                ("DEBUG", "1"),
                ("OCT", "0755"),
                ("RATIO", "0.5"),
                ("VERBOSE", "true")
            ])
        );
    }

    #[test]
    fn integer_fields_take_yaml_1_2_integers_only() {
        let limit = |v: &str| {
            registry(&format!("limits:\n  max_concurrent: {v}\n{ONE_REVIEWER}"))
                .map(|c| c.limits.max_concurrent)
        };
        assert_eq!(limit("5").unwrap(), 5);
        assert_eq!(limit("0o10").unwrap(), 8);
        assert_eq!(limit("0x10").unwrap(), 16);
        assert_eq!(limit("1_000").unwrap(), 1000);
        assert_eq!(limit("!!int '4'").unwrap(), 4);
        // YAML 1.1 octal, quoted numbers, and floats are not integers.
        for v in ["010", "\"5\"", "5.0", "1e3", "-1"] {
            assert!(limit(v).is_err(), "{v} must not read as an integer");
        }
    }

    #[test]
    fn an_omitted_value_reads_as_empty() {
        let config = registry("reviewers:\n").unwrap();
        assert!(config.reviewers.is_empty());
        let r = reviewer("env:\ncapabilities:\n").unwrap();
        assert!(r.env.is_empty());
        assert!(!r.capabilities.network);
        let v: Verdict = from_str("verdict: pass\nsummary:\nfindings:\n").unwrap();
        assert_eq!(v.summary, "");
        assert!(v.findings.is_empty());
        // A written null is not an omitted value: a list field rejects it.
        assert!(from_str::<Verdict>("verdict: pass\nsummary: ok\nfindings: ~\n").is_err());
    }

    #[test]
    fn duplicate_keys_are_errors() {
        assert!(
            reviewer("mode: advisor\n").is_err(),
            "duplicate struct field"
        );
        assert!(
            reviewer("env:\n  A: one\n  A: two\n").is_err(),
            "duplicate map key"
        );
        assert!(
            from_str::<Verdict>("verdict: pass\nsummary: ok\nverdict: block\n").is_err(),
            "a duplicated gate decision must never resolve silently"
        );
    }

    #[test]
    fn anchors_aliases_and_merge_keys_expand() {
        let config = registry(
            "reviewers:\n  - &base\n    name: a\n    trigger: &paths [src/**]\n    mode: gate\n    backend: codex\n    prompt: p\n  - <<: *base\n    name: b\n  - name: c\n    trigger: *paths\n    mode: advisor\n    prompt: q\n",
        )
        .unwrap();
        let b = &config.reviewers[1];
        assert_eq!((b.name.as_str(), b.backend.as_str()), ("b", "codex"));
        assert_eq!(config.reviewers[2].trigger.paths(), ["src/**"]);
    }

    #[test]
    fn alias_expansion_is_bounded() {
        let mut bomb = String::from("verdict: pass\nsummary: ok\na: &a [x,x,x,x,x,x,x,x,x,x]\n");
        for (name, prev) in [
            ("b", "a"),
            ("c", "b"),
            ("d", "c"),
            ("e", "d"),
            ("f", "e"),
            ("g", "f"),
            ("h", "g"),
        ] {
            bomb.push_str(&format!(
                "{name}: &{name} [{}]\n",
                vec![format!("*{prev}"); 10].join(",")
            ));
        }
        assert!(from_str::<Verdict>(&bomb).is_err());
    }

    #[test]
    fn document_size_is_bounded() {
        // Eight nodes surround the list items: the map, three keys, two scalar
        // values, the list, and its own closing scalar.
        let verdict = |items: usize| {
            from_str::<Verdict>(&format!(
                "verdict: pass\nsummary: ok\nextra: [{}x]\n",
                "x,".repeat(items)
            ))
        };
        assert!(verdict(MAX_NODES - 8).is_ok());
        assert!(verdict(MAX_NODES - 7).is_err());
    }

    #[test]
    fn non_finite_numbers_are_errors_even_under_ignored_keys() {
        for v in [".inf", "-.inf", ".nan"] {
            assert!(
                from_str::<Verdict>(&format!("verdict: pass\nsummary: ok\nextra: {v}\n")).is_err(),
                "{v}"
            );
        }
        // A string field takes the same text as text.
        let v: Verdict = from_str("verdict: pass\nsummary: .inf\n").unwrap();
        assert_eq!(v.summary, ".inf");
    }

    #[test]
    fn standard_tags_apply_and_application_tags_are_errors() {
        assert_eq!(
            reviewer("").unwrap().prompt,
            PromptSource::Inline("p".into())
        );
        let r: Reviewer<PromptSource> =
            from_str("name: r\ntrigger: [x]\nmode: !!str gate\nprompt: !!str 123\n").unwrap();
        assert_eq!(r.prompt, PromptSource::Inline("123".into()));
        // An unknown tag is not silently dropped: `!include p.md` must not
        // become the inline prompt "p.md".
        assert!(
            from_str::<Reviewer<PromptSource>>(
                "name: r\ntrigger: [x]\nmode: gate\nprompt: !include p.md\n"
            )
            .is_err()
        );
        assert!(
            from_str::<Reviewer<PromptSource>>("name: r\ntrigger: [x]\nmode: !gate\nprompt: p\n")
                .is_err()
        );
    }

    #[test]
    fn exactly_one_document() {
        for empty in ["", "# nothing yet\n", "---\n"] {
            assert!(registry(empty).unwrap().reviewers.is_empty(), "{empty:?}");
        }
        assert_eq!(
            registry(&format!("---\n{ONE_REVIEWER}...\n"))
                .unwrap()
                .reviewers
                .len(),
            1
        );
        assert!(registry(&format!("{ONE_REVIEWER}---\n{ONE_REVIEWER}")).is_err());
    }

    #[test]
    fn line_endings_and_byte_order_mark_are_transparent() {
        let crlf = ONE_REVIEWER.replace('\n', "\r\n");
        assert_eq!(registry(&crlf).unwrap().reviewers.len(), 1);
        assert_eq!(
            registry(&format!("\u{feff}{ONE_REVIEWER}"))
                .unwrap()
                .reviewers
                .len(),
            1
        );
    }

    #[test]
    fn untagged_shapes_resolve() {
        let r: Reviewer<PromptSource> =
            from_str("name: r\ntrigger: {kind: agent, prompt: 'touches auth?', paths: [src/**]}\nmode: gate\nprompt: {file: p.md}\n")
                .unwrap();
        assert_eq!(r.trigger.agent().unwrap().prompt, "touches auth?");
        assert_eq!(
            r.prompt,
            PromptSource::File(PromptFile {
                file: "p.md".into()
            })
        );
    }

    #[test]
    fn a_verdict_parses_from_yaml_or_json() {
        let yaml: Verdict =
            from_str("verdict: pass  # final\nsummary: \"Note: all good\"\n").unwrap();
        let json: Verdict =
            from_str(r#"{"verdict": "pass", "summary": "Note: all good", "findings": []}"#)
                .unwrap();
        assert_eq!(yaml, json);
        assert_eq!(yaml.decision, Decision::Pass);
        // Unknown keys are ignored, so prose ahead of an unfenced verdict reads as
        // an ignored key rather than an error.
        let prose: Verdict = from_str("Here is my verdict:\nverdict: block\nsummary: s\nfindings:\n  - kind: blocking\n    path: a.rs\n    line_start: 1\n    line_end: 2\n    detail: d\n").unwrap();
        assert_eq!(prose.decision, Decision::Block);
        // Numbers in integer fields must be written as numbers.
        assert!(from_str::<Verdict>("verdict: block\nsummary: s\nfindings:\n  - kind: blocking\n    path: a.rs\n    line_start: \"1\"\n    line_end: 2\n    detail: d\n").is_err());
    }

    #[test]
    fn errors_name_the_source_line_and_column() {
        let err = from_source_str::<Reviewer<PromptSource>>(
            "name: r\ntrigger: [x]\nmode: gates\nprompt: p\n",
            ".bastion.yaml",
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains(".bastion.yaml:3:7"), "{err}");
        assert!(
            err.contains("unknown variant `gates`, expected `gate` or `advisor`"),
            "{err}"
        );
        assert!(
            err.contains("mode: gates"),
            "the snippet quotes the line: {err}"
        );
    }
}
