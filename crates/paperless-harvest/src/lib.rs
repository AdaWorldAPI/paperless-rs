//! Harvest paperless-ngx's source into SPO ore (playbook step 1).
//!
//! Runs the two Python extractors of `ruff_python_spo` over the Django source
//! tree, counts what each delivered, and records every source stratum that no
//! harvester reads yet as slag with its reason and remedy. Nothing here
//! interprets the ore; the counts are the denominator the next pass shrinks,
//! and each slag entry names the arm that would melt it.

use std::collections::BTreeMap;
use std::path::Path;

use ruff_python_spo::PlainResidual;
use ruff_spo_triplet::ModelGraph;
use serde_json::{json, Value};

/// The IRI namespace for every subject the harvest emits.
pub const NAMESPACE: &str = "paperless";

/// What one extractor delivered.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Counts {
    /// Models (classes) in the graph.
    pub models: usize,
    /// Fields across all models.
    pub fields: usize,
    /// Public functions across all models.
    pub functions: usize,
    /// Models that carry no field at all.
    pub models_without_fields: usize,
}

impl Counts {
    /// Count a graph.
    #[must_use]
    pub fn of(graph: &ModelGraph) -> Self {
        let mut c = Self {
            models: graph.models.len(),
            ..Self::default()
        };
        for m in &graph.models {
            c.fields += m.fields.len();
            c.functions += m.functions.len();
            if m.fields.is_empty() {
                c.models_without_fields += 1;
            }
        }
        c
    }

    fn json(&self) -> Value {
        json!({
            "models": self.models,
            "fields": self.fields,
            "functions": self.functions,
            "models_without_fields": self.models_without_fields,
        })
    }
}

/// A source stratum that no harvester reads yet.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Stratum {
    /// Short stable name.
    pub name: &'static str,
    /// Path inside the checkout that holds it.
    pub source: &'static str,
    /// Why it is not read.
    pub reason: &'static str,
    /// The arm or config row that would read it.
    pub remedy: &'static str,
}

/// The strata the first harvest cannot read. Each entry was measured on
/// paperless-ngx `6ce43be` before it was written here (see the plan).
pub const UNREAD: &[Stratum] = &[
    Stratum {
        name: "backend-routes",
        source: "src/paperless/urls.py",
        reason: "ruff_python_spo reads no urlpatterns and no DRF router \
                 registrations; ruff's only route reader \
                 (ruff_python_dto_check::extractors::routes) reads Flask @bp.route",
        remedy: "Django URL arm on ruff_python_spo emitting RoutesTo / RouteScope",
    },
    Stratum {
        name: "frontend-routes",
        source: "src-ui/src/app/app-routing.module.ts",
        reason: "ruff has no TypeScript frontend",
        remedy: "Angular arm walking the TypeScript AST of the Routes table: path, \
                 component, redirectTo, canActivate, requiredPermission (plan D2)",
    },
    Stratum {
        name: "frontend-click-edges",
        source: "src-ui/src/app",
        reason: "routerLink attributes in Angular templates are not read",
        remedy: "the same Angular arm, second shape: routerLink in *.component.html",
    },
];

/// The ore of one harvest run.
pub struct Harvest {
    /// The model-shaped extractor (`ruff_python_spo::extract_with`).
    pub models: ModelGraph,
    /// The plain-Python extractor with Django model fields read
    /// ([`config`]).
    pub plain: ModelGraph,
    /// Plain-extractor residuals, counted per reason.
    pub plain_residuals: BTreeMap<String, usize>,
    /// The plain-extractor residual rows themselves, for [`slag_map`].
    pub residuals: Vec<PlainResidual>,
}

/// The plain extractor's config for paperless-ngx: Django model fields
/// (`models.<Kind>(...)`) are read as fields, and `T | None` annotations
/// read as `T`. Each setting is a melt the slag map named.
#[must_use]
pub fn config() -> ruff_python_spo::PlainDrillConfig {
    ruff_python_spo::PlainDrillConfig {
        django_model_fields: true,
        unwrap_optional_annotation: true,
    }
}

/// Run both extractors over `src` (paperless-ngx's `src/` directory).
#[must_use]
pub fn harvest(src: &Path) -> Harvest {
    let models = ruff_python_spo::extract_with(src, NAMESPACE);
    let (plain, residuals) =
        ruff_python_spo::extract_plain_tree_with_config(src, NAMESPACE, config());
    let mut plain_residuals = BTreeMap::new();
    for r in &residuals {
        *plain_residuals
            .entry(format!("{:?}", r.reason))
            .or_insert(0) += 1;
    }
    Harvest {
        models,
        plain,
        plain_residuals,
        residuals,
    }
}

/// The slag file: one entry per unread stratum whose source exists in the
/// checkout. A stratum whose source is absent is reported as such, never as
/// slag, so a moved file is visible instead of silently counted.
#[must_use]
pub fn slag(checkout: &Path) -> Value {
    let entries: Vec<Value> = UNREAD
        .iter()
        .map(|s| {
            let present = checkout.join(s.source).exists();
            json!({
                "stratum": s.name,
                "source": s.source,
                "source_present": present,
                "reason": if present { s.reason } else { "source missing from the checkout" },
                "remedy": s.remedy,
            })
        })
        .collect();
    json!({ "version": 1, "app": NAMESPACE, "unread": entries })
}

/// What a slag-map rule says about the residuals it matches.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    /// A named arm or config setting would melt it into fields or edges.
    Melt,
    /// It stays slag on purpose.
    Inert,
}

impl Verdict {
    fn as_str(self) -> &'static str {
        match self {
            Self::Melt => "melt",
            Self::Inert => "inert",
        }
    }
}

/// One line of the slag-map config: five globs, a verdict and its note.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rule {
    /// Glob over the residual reason (`NonLiteralAssign`).
    pub reason: String,
    /// Glob over the residual detail (`call:CharField`).
    pub detail: String,
    /// Glob over the dotted module (`documents.serialisers`).
    pub module: String,
    /// Glob over the enclosing class.
    pub context: String,
    /// Glob over the site's name.
    pub name: String,
    /// The verdict.
    pub verdict: Verdict,
    /// The arm or setting that melts it, or why it stays inert.
    pub note: String,
}

/// Parse the slag-map config: `#` comments and blank lines are skipped,
/// every other line has exactly seven tab-separated columns.
///
/// # Errors
/// A line with another column count or an unknown verdict, naming its
/// 1-based line number.
pub fn parse_rules(text: &str) -> Result<Vec<Rule>, String> {
    let mut rules = Vec::new();
    for (i, line) in text.lines().enumerate() {
        if line.trim().is_empty() || line.trim_start().starts_with('#') {
            continue;
        }
        let cols: Vec<&str> = line.split('\t').collect();
        let [reason, detail, module, context, name, verdict, note] = cols.as_slice() else {
            return Err(format!(
                "line {}: expected 7 tab-separated columns, found {}",
                i + 1,
                cols.len()
            ));
        };
        let verdict = match *verdict {
            "melt" => Verdict::Melt,
            "inert" => Verdict::Inert,
            other => return Err(format!("line {}: unknown verdict {other:?}", i + 1)),
        };
        rules.push(Rule {
            reason: (*reason).to_string(),
            detail: (*detail).to_string(),
            module: (*module).to_string(),
            context: (*context).to_string(),
            name: (*name).to_string(),
            verdict,
            note: (*note).to_string(),
        });
    }
    Ok(rules)
}

/// `*` matches any run of characters (including none); every other
/// character matches itself.
#[must_use]
pub fn glob(pattern: &str, text: &str) -> bool {
    let mut parts = pattern.split('*');
    let first = parts.next().unwrap_or_default();
    let Some(mut rest) = text.strip_prefix(first) else {
        return false;
    };
    let parts: Vec<&str> = parts.collect();
    let Some((last, middle)) = parts.split_last() else {
        return rest.is_empty();
    };
    for part in middle {
        match rest.find(part) {
            Some(at) => rest = &rest[at + part.len()..],
            None => return false,
        }
    }
    rest.len() >= last.len() && rest.ends_with(last)
}

/// The index of the first rule that matches `r`.
#[must_use]
pub fn classify(rules: &[Rule], r: &PlainResidual) -> Option<usize> {
    let reason = format!("{:?}", r.reason);
    rules.iter().position(|rule| {
        glob(&rule.reason, &reason)
            && glob(&rule.detail, r.detail.as_deref().unwrap_or_default())
            && glob(&rule.module, &r.module)
            && glob(&rule.context, r.context.as_deref().unwrap_or_default())
            && glob(&rule.name, r.name.as_deref().unwrap_or_default())
    })
}

/// A slag-map group: the matching rule (if any), reason and detail.
type GroupKey = (Option<usize>, String, String);

/// The slag map: every residual grouped by the rule that matched it (or
/// `triage` when none did) and its reason and detail, ranked by count,
/// with up to three addresses each, plus totals per verdict.
#[must_use]
pub fn slag_map(h: &Harvest, rules: &[Rule]) -> Value {
    let mut groups: BTreeMap<GroupKey, (usize, Vec<String>)> = BTreeMap::new();
    for r in &h.residuals {
        let key = (
            classify(rules, r),
            format!("{:?}", r.reason),
            r.detail.clone().unwrap_or_default(),
        );
        let entry = groups.entry(key).or_default();
        entry.0 += 1;
        if entry.1.len() < 3 {
            entry.1.push(format!(
                "{}:{}:{}",
                r.module,
                r.context.as_deref().unwrap_or_default(),
                r.name.as_deref().unwrap_or_default()
            ));
        }
    }
    let mut totals: BTreeMap<&str, usize> = BTreeMap::new();
    let mut rows: Vec<(usize, Value)> = groups
        .into_iter()
        .map(|((rule, reason, detail), (count, examples))| {
            let (verdict, note) = rule.map_or(("triage", ""), |i| {
                (rules[i].verdict.as_str(), rules[i].note.as_str())
            });
            *totals.entry(verdict).or_insert(0) += count;
            (
                count,
                json!({
                    "count": count,
                    "reason": reason,
                    "detail": detail,
                    "verdict": verdict,
                    "note": note,
                    "examples": examples,
                }),
            )
        })
        .collect();
    rows.sort_by(|a, b| {
        b.0.cmp(&a.0)
            .then_with(|| a.1["reason"].as_str().cmp(&b.1["reason"].as_str()))
            .then_with(|| a.1["detail"].as_str().cmp(&b.1["detail"].as_str()))
            .then_with(|| a.1["verdict"].as_str().cmp(&b.1["verdict"].as_str()))
    });
    json!({
        "version": 1,
        "app": NAMESPACE,
        "residuals": h.residuals.len(),
        "totals": totals,
        "groups": rows.into_iter().map(|(_, v)| v).collect::<Vec<_>>(),
    })
}

/// The receipt: what was read, from which revision, and what each extractor
/// delivered. Sorted keys, no timestamp, no absolute path.
#[must_use]
pub fn receipt(h: &Harvest, source_rev: &str) -> Value {
    json!({
        "version": 1,
        "app": NAMESPACE,
        "source_rev": source_rev,
        "root": "src",
        "extractors": {
            "models": Counts::of(&h.models).json(),
            "plain": Counts::of(&h.plain).json(),
        },
        "plain_residuals": h.plain_residuals,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> std::path::PathBuf {
        let d =
            std::env::temp_dir().join(format!("paperless-harvest-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).expect("scratch");
        d
    }

    #[test]
    fn a_present_source_is_slag_and_an_absent_one_is_reported_missing() {
        let root = scratch("slag");
        std::fs::create_dir_all(root.join("src/paperless")).expect("dir");
        std::fs::write(root.join("src/paperless/urls.py"), "urlpatterns = []\n").expect("write");
        let s = slag(&root);
        let entries = s["unread"].as_array().expect("array");
        assert_eq!(entries.len(), UNREAD.len());
        let by = |n: &str| {
            entries
                .iter()
                .find(|e| e["stratum"] == n)
                .expect("entry")
                .clone()
        };
        assert_eq!(by("backend-routes")["source_present"], true);
        assert_eq!(by("backend-routes")["reason"], UNREAD[0].reason);
        assert_eq!(by("frontend-routes")["source_present"], false);
        assert_eq!(
            by("frontend-routes")["reason"],
            "source missing from the checkout"
        );
    }

    fn residual(module: &str, context: Option<&str>, name: &str) -> PlainResidual {
        PlainResidual {
            reason: ruff_python_spo::PlainResidualReason::ModuleConstant,
            module: module.to_string(),
            context: context.map(str::to_string),
            name: Some(name.to_string()),
            detail: None,
        }
    }

    #[test]
    fn glob_matches_runs_and_anchors_both_ends() {
        assert!(glob("*", ""));
        assert!(glob("*Serializer", "UserSerializer"));
        assert!(!glob("*Serializer", "UserSerializerMixin"));
        assert!(glob("*.tests.*", "documents.tests.test_api"));
        assert!(!glob("*.tests.*", "documents.testsuite"));
        assert!(glob("call:*", "call:CharField"));
        assert!(!glob("call:*", "name"));
        assert!(glob("a*b*c", "abc"));
        assert!(!glob("a*b*c", "acb"));
        assert!(glob("ab", "ab") && !glob("ab", "abc"));
    }

    #[test]
    fn parse_rules_requires_exactly_seven_columns_and_a_known_verdict() {
        let ok = "# comment\n\n*\t*\t*.tests.*\t*\t*\tinert\ttest code\n";
        let rules = parse_rules(ok).expect("parses");
        assert_eq!(rules.len(), 1);
        assert_eq!(rules[0].verdict, Verdict::Inert);
        let six = "*\t*\t*\t*\t*\tinert\n";
        assert!(parse_rules(six).expect_err("six").contains("line 1"));
        let eight = "*\t*\t*\t*\t*\tinert\tnote\textra\n";
        assert!(parse_rules(eight).is_err());
        let bad = "*\t*\t*\t*\t*\tmaybe\tnote\n";
        assert!(parse_rules(bad).expect_err("verdict").contains("maybe"));
    }

    #[test]
    fn first_matching_rule_wins_and_unmatched_residuals_are_triage() {
        let rules = parse_rules(
            "*\t*\t*.tests.*\t*\t*\tinert\ttest code\n\
             ModuleConstant\t*\tpaperless.settings*\t*\t*\tmelt\tsettings arm\n\
             ModuleConstant\t*\t*\t*\t*\tinert\tcatch-all\n",
        )
        .expect("rules");
        // can fire: a settings constant reaches rule 1, not the catch-all.
        assert_eq!(
            classify(
                &rules,
                &residual("paperless.settings.__init__", None, "DEBUG")
            ),
            Some(1)
        );
        // order matters: a test module hits rule 0 even though it is a constant.
        assert_eq!(
            classify(&rules, &residual("documents.tests.test_x", None, "X")),
            Some(0)
        );
        let h = Harvest {
            models: ModelGraph::new(NAMESPACE),
            plain: ModelGraph::new(NAMESPACE),
            plain_residuals: BTreeMap::new(),
            residuals: vec![
                residual("paperless.settings.__init__", None, "DEBUG"),
                residual("paperless.settings.__init__", None, "SECRET"),
                residual("documents.tests.test_x", None, "X"),
                PlainResidual {
                    reason: ruff_python_spo::PlainResidualReason::NestedClass,
                    ..residual("documents.models", Some("Tag"), "Meta")
                },
            ],
        };
        let map = slag_map(&h, &rules);
        assert_eq!(map["residuals"], 4);
        assert_eq!(map["totals"]["melt"], 2);
        assert_eq!(map["totals"]["inert"], 1);
        // stays silent: a residual no rule covers is reported, never absorbed.
        assert_eq!(map["totals"]["triage"], 1);
        assert_eq!(map["groups"][0]["count"], 2, "groups are ranked by count");
        assert_eq!(map["groups"][0]["note"], "settings arm");
    }

    #[test]
    fn the_committed_slag_map_parses() {
        let text = include_str!("../../../codegraph/slag-map.conf");
        let rules = parse_rules(text).expect("codegraph/slag-map.conf parses");
        assert!(rules.len() >= 10);
    }

    #[test]
    fn django_model_fields_are_read() {
        let root = scratch("django");
        std::fs::write(
            root.join("models.py"),
            "from django.db import models\n\nclass Tag(models.Model):\n    \
             name = models.CharField(max_length=128)\n    \
             owner = models.ForeignKey(User, null=True, on_delete=models.SET_NULL)\n",
        )
        .expect("write");
        let h = harvest(&root);
        let tag = h
            .plain
            .models
            .iter()
            .find(|m| m.name == "models_Tag")
            .expect("Tag");
        assert_eq!(tag.fields.len(), 2);
        let owner = tag
            .fields
            .iter()
            .find(|f| f.name == "owner")
            .expect("owner");
        assert_eq!(owner.relation_kind.as_deref(), Some("many2one"));
        assert_eq!(owner.target.as_deref(), Some("User"));
        assert!(!h.plain_residuals.contains_key("NonLiteralAssign"));
    }

    #[test]
    fn plain_extraction_counts_a_class_and_its_literal_constant() {
        let root = scratch("plain");
        std::fs::write(
            root.join("m.py"),
            "class Box:\n    LIMIT = 5\n\n    def open(self):\n        return self.LIMIT\n",
        )
        .expect("write");
        let h = harvest(&root);
        let c = Counts::of(&h.plain);
        assert_eq!(c.models, 1);
        assert_eq!(c.fields, 1);
        assert_eq!(c.functions, 1);
        assert_eq!(
            Counts::of(&h.models),
            Counts::default(),
            "no Odoo model in plain Python"
        );
    }
}
