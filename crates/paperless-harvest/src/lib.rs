//! Harvest paperless-ngx's source into SPO ore (playbook step 1).
//!
//! Runs the two Python extractors of `ruff_python_spo` over the Django source
//! tree, counts what each delivered, and records every source stratum that no
//! harvester reads yet as slag with its reason and remedy. Nothing here
//! interprets the ore; the counts are the denominator the next pass shrinks,
//! and each slag entry names the arm that would melt it.

use std::collections::BTreeMap;
use std::path::Path;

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
}

/// The plain extractor's config for paperless-ngx: Django model fields
/// (`models.<Kind>(...)`) are read as fields.
#[must_use]
pub fn config() -> ruff_python_spo::PlainDrillConfig {
    ruff_python_spo::PlainDrillConfig {
        django_model_fields: true,
        ..ruff_python_spo::PlainDrillConfig::default()
    }
}

/// Run both extractors over `src` (paperless-ngx's `src/` directory).
#[must_use]
pub fn harvest(src: &Path) -> Harvest {
    let models = ruff_python_spo::extract_with(src, NAMESPACE);
    let (plain, residuals) =
        ruff_python_spo::extract_plain_tree_with_config(src, NAMESPACE, config());
    let mut plain_residuals = BTreeMap::new();
    for r in residuals {
        *plain_residuals
            .entry(format!("{:?}", r.reason))
            .or_insert(0) += 1;
    }
    Harvest {
        models,
        plain,
        plain_residuals,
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
