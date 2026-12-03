use super::*;

impl VaultStore {
    /// Loads every belief in `beliefs/`. Reads both the single-belief files written by
    /// `upsert_belief` and the M1 multi-belief files (`beliefs:` list in frontmatter).
    /// Single-belief files win over a multi-belief entry with the same id.
    pub fn load_beliefs(&self) -> Result<Vec<BeliefRecord>, VaultError> {
        let mut paths = Vec::new();
        for entry in fs::read_dir(self.beliefs_dir()).map_err(|e| VaultError::Io {
            path: self.beliefs_dir(),
            source: e,
        })? {
            let path = entry
                .map_err(|e| VaultError::Io {
                    path: self.beliefs_dir(),
                    source: e,
                })?
                .path();
            if path.extension().and_then(|e| e.to_str()) == Some("md") {
                paths.push(path);
            }
        }
        paths.sort();
        let mut by_id: BTreeMap<BeliefId, (bool, BeliefRecord)> = BTreeMap::new();
        for path in paths {
            let Ok(parsed) = Self::parse_belief_file(&path) else {
                continue;
            };
            for (single, rec) in parsed {
                match by_id.get(&rec.id) {
                    Some((true, _)) if !single => {}
                    _ => {
                        by_id.insert(rec.id.clone(), (single, rec));
                    }
                }
            }
        }
        Ok(by_id.into_values().map(|(_, r)| r).collect())
    }

    /// Parses one belief file into `(is_single_belief_file, record)` pairs.
    pub fn parse_belief_file(path: &Path) -> Result<Vec<(bool, BeliefRecord)>, VaultError> {
        let raw = fs::read_to_string(path).map_err(|e| VaultError::Io {
            path: path.to_path_buf(),
            source: e,
        })?;
        let Ok((yaml, _)) = split_frontmatter(&raw, path) else {
            return Ok(Vec::new());
        };
        let yaml_err = |e| VaultError::Yaml {
            path: path.to_path_buf(),
            source: e,
        };
        let value: serde_yaml_ng::Value = serde_yaml_ng::from_str(yaml).map_err(yaml_err)?;
        if value.get("beliefs").is_some() {
            let fm: BeliefsFrontmatter = serde_yaml_ng::from_value(value).map_err(yaml_err)?;
            Ok(fm.beliefs.into_iter().map(|b| (false, b)).collect())
        } else {
            let rec: BeliefRecord = serde_yaml_ng::from_value(value).map_err(yaml_err)?;
            Ok(vec![(true, rec)])
        }
    }

    /// Writes `beliefs/<id>.md` atomically. Re-upserting the same id rewrites the same file.
    pub fn upsert_belief(&self, belief: &BeliefRecord) -> Result<(), VaultError> {
        let path = self.belief_path(&belief.id);
        let yaml = serde_yaml_ng::to_string(belief).map_err(|e| VaultError::Yaml {
            path: path.clone(),
            source: e,
        })?;
        let status = match belief.status {
            BeliefStatus::ActiveMisconception => "active misconception",
            BeliefStatus::VerifiedMentalModel => "verified mental model",
            BeliefStatus::Resolved => "resolved",
        };
        let mut doc = format!("---\n{yaml}");
        if !yaml.ends_with('\n') {
            doc.push('\n');
        }
        doc.push_str(&format!(
            "---\n# Belief\n\n{}\n\n## Reasoning pattern\n\n{}\n\n## Status\n\n{status}\n",
            belief.proposition, belief.reasoning_pattern
        ));
        atomic_write(&path, doc.as_bytes())
    }

    pub fn set_belief_status(
        &self,
        id: &BeliefId,
        status: BeliefStatus,
        at: DateTime<Utc>,
    ) -> Result<BeliefRecord, VaultError> {
        let direct = self.belief_path(id);
        let mut belief = if direct.exists() {
            Self::parse_belief_file(&direct)?
                .into_iter()
                .map(|(_, b)| b)
                .find(|b| &b.id == id)
        } else {
            None
        };
        if belief.is_none() {
            belief = self.load_beliefs()?.into_iter().find(|b| &b.id == id);
        }
        let mut belief = belief.ok_or_else(|| VaultError::BeliefNotFound(id.clone()))?;
        belief.status = status;
        belief.updated_at = at;
        self.upsert_belief(&belief)?;
        Ok(belief)
    }

}
