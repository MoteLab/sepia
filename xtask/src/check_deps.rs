use std::collections::{BTreeMap, BTreeSet};
use std::error::Error;
use std::process::Command;

use serde::Deserialize;

const ALLOWED: &[(&str, &[&str])] = &[
    ("sepia-core", &[]),
    ("sepia-epub", &["sepia-core"]),
    ("sepia-layout", &["sepia-core"]),
    ("sepia-render", &["sepia-core", "sepia-layout"]),
    ("sepia-storage", &["sepia-core"]),
    (
        "sepia-app",
        &[
            "sepia-core",
            "sepia-epub",
            "sepia-layout",
            "sepia-render",
            "sepia-storage",
        ],
    ),
];

#[derive(Deserialize)]
struct Metadata {
    packages: Vec<Package>,
}

#[derive(Deserialize)]
struct Package {
    name: String,
    dependencies: Vec<Dependency>,
}

#[derive(Deserialize)]
struct Dependency {
    name: String,
    // Cargo reports null for a normal dependency.
    kind: Option<String>,
}

pub fn check() -> Result<(), Box<dyn Error>> {
    // Inspect manifest declarations, including inactive targets, optional, dev and
    // build dependencies. Cargo keeps the original package name even for aliases.
    let output = Command::new("cargo")
        .args(["metadata", "--locked", "--no-deps", "--format-version", "1"])
        .output()?;
    if !output.status.success() {
        return Err(String::from_utf8_lossy(&output.stderr).into_owned().into());
    }
    let Metadata { packages } = serde_json::from_slice(&output.stdout)?;
    let violations = validate_packages(&packages);
    if !violations.is_empty() {
        return Err(format!("invalid workspace dependencies:\n{}", violations.join("\n")).into());
    }
    println!("Workspace dependency checks passed.");
    Ok(())
}

fn validate_packages(packages: &[Package]) -> Vec<String> {
    let members: BTreeSet<_> = packages.iter().map(|p| p.name.as_str()).collect();
    let mut violations = Vec::new();
    for &(name, _) in ALLOWED {
        if !members.contains(name) {
            violations.push(format!("missing workspace package: {name}"));
        }
    }

    for package in packages {
        let rule = ALLOWED.iter().find(|(name, _)| *name == package.name);
        let mut forbidden = BTreeMap::<&str, BTreeSet<&str>>::new();
        for dep in &package.dependencies {
            let target = dep.name.as_str();
            let invalid = if target == "cpui" {
                package.name != "sepia-app"
            } else {
                members.contains(target)
                    && rule.is_some_and(|(_, allowed)| !allowed.contains(&target))
            };
            if invalid {
                let kind = dep.kind.as_deref().unwrap_or("normal");
                forbidden.entry(target).or_default().insert(kind);
            }
        }
        for (target, kinds) in forbidden {
            let kinds = kinds.into_iter().collect::<Vec<_>>().join(", ");
            violations.push(format!("{} -> {target} ({kinds})", package.name));
        }
    }
    violations
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn workspace() -> Vec<Package> {
        serde_json::from_value(json!([
            {"name": "sepia-core", "dependencies": [{"name": "serde"}]},
            {"name": "sepia-epub", "dependencies": [{"name": "sepia-core"}]},
            {"name": "sepia-layout", "dependencies": [{"name": "sepia-core"}]},
            {"name": "sepia-render", "dependencies": [{"name": "sepia-layout"}, {"name": "sepia-core"}]},
            {"name": "sepia-storage", "dependencies": [{"name": "sepia-core"}]},
            {"name": "sepia-app", "dependencies": [{"name": "sepia-render"}, {"name": "cpui"}]},
            {"name": "xtask", "dependencies": [{"name": "serde_json"}]}
        ])).unwrap()
    }

    #[test]
    fn accepts_allowed_workspace_and_external_dependencies() {
        assert!(validate_packages(&workspace()).is_empty());
    }

    #[test]
    fn rejects_business_edges_and_dependencies_on_tooling() {
        let mut packages = workspace();
        let layout = packages
            .iter_mut()
            .find(|p| p.name == "sepia-layout")
            .unwrap();
        layout.dependencies = serde_json::from_value(json!([
            {"name": "sepia-epub", "kind": "build"},
            {"name": "xtask", "kind": null, "target": "cfg(windows)", "optional": true}
        ]))
        .unwrap();
        assert_eq!(
            validate_packages(&packages),
            [
                "sepia-layout -> sepia-epub (build)",
                "sepia-layout -> xtask (normal)"
            ]
        );
    }

    #[test]
    fn rejects_renamed_cpui_outside_app_including_tools() {
        let mut packages = workspace();
        for package in &mut packages {
            if matches!(package.name.as_str(), "sepia-core" | "xtask") {
                package.dependencies = serde_json::from_value(json!([
                    {"name": "cpui", "rename": "ui", "kind": "dev"}
                ]))
                .unwrap();
            }
        }
        assert_eq!(
            validate_packages(&packages),
            ["sepia-core -> cpui (dev)", "xtask -> cpui (dev)"]
        );
    }

    #[test]
    fn groups_dependency_kinds_once_per_edge_across_targets() {
        let mut packages = workspace();
        let layout = packages
            .iter_mut()
            .find(|p| p.name == "sepia-layout")
            .unwrap();
        layout.dependencies = serde_json::from_value(json!([
            {"name": "sepia-epub", "kind": null},
            {"name": "sepia-epub", "kind": "dev"},
            {"name": "sepia-epub", "kind": "dev", "target": "cfg(windows)"}
        ]))
        .unwrap();
        assert_eq!(
            validate_packages(&packages),
            ["sepia-layout -> sepia-epub (dev, normal)"]
        );
    }
}
