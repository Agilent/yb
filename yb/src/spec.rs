use crate::data_model::Layer;
use crate::errors::YbResult;
use color_eyre::Help;
use itertools::Itertools;
use serde::de::{MapAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize};
use serde_saphyr::options::{DuplicateKeyPolicy, MergeKeyPolicy, Options};
use std::collections::{HashMap, HashSet};
use std::fmt;
use std::fs::File;
use std::path::{Path, PathBuf};

const SPEC_FORMAT_VERSION: u32 = 1;

const fn default_format_version() -> u32 {
    SPEC_FORMAT_VERSION
}

pub(crate) fn spec_yaml_options() -> Options {
    // Repositories, remotes, and layers use the written YAML keys as names.
    serde_saphyr::options! {
        duplicate_keys: DuplicateKeyPolicy::PassThrough,
        merge_keys: MergeKeyPolicy::AsOrdinary,
    }
}

#[derive(Debug, Serialize, Deserialize, Clone, Eq, PartialEq)]
pub struct Spec {
    header: SpecHeader,

    #[serde(deserialize_with = "deserialize_and_inject_key")]
    pub(crate) repos: HashMap<String, SpecRepo>,
}

pub fn deserialize_and_inject_key<'de, D>(
    deserializer: D,
) -> Result<HashMap<String, SpecRepo>, D::Error>
where
    D: Deserializer<'de>,
{
    struct MapVisitor;

    impl<'de> Visitor<'de> for MapVisitor {
        type Value = HashMap<String, SpecRepo>;

        fn expecting(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
            formatter.write_str("a map of records")
        }

        fn visit_map<M>(self, mut map: M) -> Result<Self::Value, M::Error>
        where
            M: MapAccess<'de>,
        {
            let mut values = HashMap::new();

            while let Some((key, mut record)) = map.next_entry::<String, SpecRepo>()? {
                // Inject key as name
                record.name = key.clone();
                values.insert(key, record);
            }

            Ok(values)
        }
    }

    deserializer.deserialize_map(MapVisitor)
}

impl Spec {
    pub fn load(path: &Path) -> YbResult<Self> {
        let f = File::open(path)?;
        let ret: Self = serde_saphyr::from_reader_with_options(f, spec_yaml_options())?;

        // Validation: ensure no overlap between repo URLs
        let mut urls_to_repos: HashMap<&String, HashSet<&String>> = HashMap::new();
        for (repo_name, spec_repo) in &ret.repos {
            urls_to_repos
                .entry(&spec_repo.url)
                .or_default()
                .insert(repo_name);
        }

        for (url, repo_names) in urls_to_repos {
            if repo_names.len() > 1 {
                return Err(eyre::eyre!(
                    "URL {} corresponds to more than one spec repo: {}",
                    url,
                    repo_names.into_iter().join(", ")
                )
                .suppress_backtrace(true));
            }
        }

        // Validation: a refspec that's all-hex but not a full-length hash is almost
        // certainly a typo'd commit hash rather than a real branch name.
        for spec_repo in ret.repos.values() {
            if looks_like_truncated_hash(&spec_repo.refspec) {
                return Err(eyre::eyre!(
                    "repo {}: refspec '{}' looks like a truncated commit hash - yb requires \
                     the full 40 (or 64) character hash to pin a commit",
                    spec_repo.name,
                    spec_repo.refspec
                )
                .suppress_backtrace(true));
            }
        }

        Ok(ret)
    }

    pub fn name(&self) -> String {
        self.header.name.clone()
    }
}

#[derive(Debug, Serialize, Deserialize, Clone, Eq, PartialEq)]
pub struct SpecHeader {
    #[serde(alias = "version", default = "default_format_version")]
    format_version: u32,
    name: String,
}

// https://github.com/serde-rs/serde/issues/1098#issuecomment-760711617
fn deserialize_null_default<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    T: Default + Deserialize<'de>,
    D: Deserializer<'de>,
{
    let opt = Option::deserialize(deserializer)?;
    Ok(opt.unwrap_or_default())
}

/// Classification of a `refspec` string: either a branch name or a full commit hash.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RefSpecKind {
    Branch(String),
    /// Full hex commit hash (40 chars for SHA-1, 64 for SHA-256), already validated.
    Commit(String),
}

impl RefSpecKind {
    /// A `refspec` is only treated as a pinned commit when it is a full-length hex
    /// string - this mirrors how `git checkout`/`git rev-parse` already disambiguate
    /// commit-ish vs ref-ish arguments.
    pub fn classify(refspec: &str) -> RefSpecKind {
        if is_full_commit_hash(refspec) {
            RefSpecKind::Commit(refspec.to_string())
        } else {
            RefSpecKind::Branch(refspec.to_string())
        }
    }
}

fn is_full_commit_hash(s: &str) -> bool {
    matches!(s.len(), 40 | 64) && s.chars().all(|c| c.is_ascii_hexdigit())
}

/// A refspec that's all-hex but not a valid full-length hash is neither a plausible
/// branch name nor a usable pin - almost certainly a typo'd commit hash.
fn looks_like_truncated_hash(s: &str) -> bool {
    s.len() >= 6 && s.len() < 40 && s.chars().all(|c| c.is_ascii_hexdigit())
}

#[derive(Debug, Serialize, Deserialize, Clone, Eq, PartialEq)]
#[serde(from = "SpecRepoFields")]
pub struct SpecRepo {
    pub(crate) name: String,
    pub(crate) url: String,
    pub(crate) refspec: String,
    #[serde(rename = "obsolete-remotes")]
    pub(crate) obsolete_remotes: Vec<String>,
    // each entry is a layer name
    pub(crate) layers: Option<HashMap<String, ()>>,
}

#[derive(Deserialize)]
struct SpecRepoFields {
    url: String,
    refspec: String,
    #[serde(
        rename = "extra-remotes",
        default,
        deserialize_with = "deserialize_null_default"
    )]
    extra_remotes: HashMap<String, LegacySpecRemote>,
    #[serde(rename = "obsolete-remotes")]
    obsolete_remotes: Option<ObsoleteRemotes>,
    layers: Option<HashMap<String, ()>>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum ObsoleteRemotes {
    Urls(Vec<String>),
    Named(HashMap<String, LegacySpecRemote>),
}

impl From<SpecRepoFields> for SpecRepo {
    fn from(fields: SpecRepoFields) -> Self {
        let mut obsolete_remotes = match fields.obsolete_remotes {
            Some(ObsoleteRemotes::Urls(urls)) => urls,
            Some(ObsoleteRemotes::Named(remotes)) => {
                remotes.into_values().map(|remote| remote.url).collect()
            }
            None => Vec::new(),
        };
        obsolete_remotes.extend(fields.extra_remotes.into_values().map(|remote| remote.url));
        obsolete_remotes.sort_unstable();
        obsolete_remotes.dedup();

        Self {
            name: String::new(),
            url: fields.url,
            refspec: fields.refspec,
            obsolete_remotes,
            layers: fields.layers,
        }
    }
}

#[derive(Debug, PartialEq, Eq, Hash)]
pub enum SpecRepoLayer {
    Root,
    Named(String),
}

impl SpecRepo {
    pub(crate) fn is_obsolete_url(&self, url: &str) -> bool {
        url != self.url
            && self
                .obsolete_remotes
                .iter()
                .any(|obsolete_url| obsolete_url == url)
    }

    pub fn refspec_kind(&self) -> RefSpecKind {
        RefSpecKind::classify(&self.refspec)
    }

    pub fn layers(&self) -> Option<HashSet<SpecRepoLayer>> {
        self.layers.clone().map(|layer_names| {
            layer_names
                .keys()
                .map(|name| match name.as_str() {
                    "." => SpecRepoLayer::Root,
                    _ => SpecRepoLayer::Named(name.clone()),
                })
                .collect()
        })
    }

    pub fn resolved_layers(&self, repo_path: PathBuf) -> Option<HashSet<Layer>> {
        let repo_dir_name = repo_path.file_name().unwrap().to_str().unwrap().to_string();
        self.layers().map(|mut layers| {
            layers
                .drain()
                .map(|layer| match layer {
                    SpecRepoLayer::Root => Layer {
                        name: repo_dir_name.clone(),
                        path: repo_path.clone(),
                    },
                    SpecRepoLayer::Named(name) => Layer {
                        name: name.clone(),
                        path: repo_path.join(name),
                    },
                })
                .collect()
        })
    }
}

#[derive(Deserialize)]
struct LegacySpecRemote {
    url: String,
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct ActiveSpec {
    pub(crate) spec: Spec,
    pub(crate) from_stream: String,
}

impl ActiveSpec {
    pub fn name(&self) -> String {
        self.spec.header.name.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn merges_legacy_remote_entries_with_obsolete_remotes() {
        for obsolete_remotes in [
            "- https://example.com/upstream\n            - https://example.com/mirror",
            "upstream: { url: https://example.com/upstream }\n            mirror: { url: https://example.com/mirror }",
        ] {
            let yaml = format!(
                "\
header: {{ name: zeus }}
repos:
    poky:
        url: https://example.com/fork
        refspec: zeus
        extra-remotes:
            upstream: {{ url: https://example.com/old-upstream }}
            mirror: {{ url: https://example.com/mirror }}
        obsolete-remotes:
            {obsolete_remotes}
",
            );
            let spec: Spec =
                serde_saphyr::from_str_with_options(&yaml, spec_yaml_options()).unwrap();
            let expected = [
                "https://example.com/mirror",
                "https://example.com/old-upstream",
                "https://example.com/upstream",
            ];
            assert_eq!(spec.repos["poky"].obsolete_remotes, expected);
            let serialized = serde_json::to_value(&spec).unwrap();
            assert_eq!(
                serialized["repos"]["poky"]["obsolete-remotes"],
                serde_json::json!(expected)
            );
        }
    }

    #[test]
    fn refspec_kind_classifies_full_hashes_as_commits() {
        let sha1 = "a".repeat(40);
        let sha256 = "b".repeat(64);
        assert_eq!(
            RefSpecKind::classify(&sha1),
            RefSpecKind::Commit(sha1.clone())
        );
        assert_eq!(
            RefSpecKind::classify(&sha256),
            RefSpecKind::Commit(sha256.clone())
        );

        let mixed_case = "ABCDEF0123456789abcdef0123456789ABCDEF01";
        assert_eq!(
            RefSpecKind::classify(mixed_case),
            RefSpecKind::Commit(mixed_case.to_string())
        );
    }

    #[test]
    fn refspec_kind_classifies_branch_names_as_branches() {
        for branch in ["scarthgap", "rel-v2024.2", "scarthgap/rust", "master"] {
            assert_eq!(
                RefSpecKind::classify(branch),
                RefSpecKind::Branch(branch.to_string())
            );
        }
    }

    #[test]
    fn looks_like_truncated_hash_rejects_short_hex_strings_only() {
        assert!(looks_like_truncated_hash("a1b2c3d"));
        assert!(!looks_like_truncated_hash("scarthgap"));
        assert!(!looks_like_truncated_hash(&"a".repeat(40)));
    }

    #[test]
    fn load_preserves_literal_layer_names() {
        let dir = tempfile::tempdir().unwrap();
        let spec_path = dir.path().join("spec.yaml");
        std::fs::write(
            &spec_path,
            r#"header:
  version: 1
  name: example
repos:
  poky:
    url: /tmp/poky
    refspec: main
    layers:
      .:
      0xB:
      11:
      <<:
"#,
        )
        .unwrap();

        let spec = Spec::load(&spec_path).unwrap();
        assert_eq!(
            spec.repos["poky"].layers().unwrap(),
            HashSet::from([
                SpecRepoLayer::Root,
                SpecRepoLayer::Named("0xB".into()),
                SpecRepoLayer::Named("11".into()),
                SpecRepoLayer::Named("<<".into()),
            ])
        );
    }

    #[test]
    fn load_rejects_truncated_hash_refspec() {
        let dir = tempfile::tempdir().unwrap();
        let spec_path = dir.path().join("spec.yaml");
        std::fs::write(
            &spec_path,
            concat!(
                "header:\n",
                "    name: \"test\"\n",
                "repos:\n",
                "    some-repo:\n",
                "        url: \"https://example.com/some-repo.git\"\n",
                "        refspec: \"a1b2c3d\"\n",
            ),
        )
        .unwrap();

        let err = Spec::load(&spec_path).unwrap_err();
        assert!(err.to_string().contains("truncated commit hash"));
    }
}
