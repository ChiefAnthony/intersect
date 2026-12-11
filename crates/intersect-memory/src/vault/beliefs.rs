use super::*;

impl VaultStore {
    /// Loads every belief in `beliefs/`. Reads both the single-belief files written by
    /// `upsert_belief` and the M1 multi-belief files (`beliefs:` list in frontmatter).
    /// Single-belief files win over a multi-belief entry with the same id.
    pub fn load_beliefs(&self) -> Result<Vec<BeliefRecord>, VaultError> {
        Ok((*self.load_beliefs_arc()?).clone())
    }

    pub fn load_beliefs_arc(&self) -> Result<Arc<Vec<BeliefRecord>>, VaultError> {
        let gen_before = self.external_generation.load(Ordering::Acquire);
        let dir_stamp = FileStamp::of_path(&self.beliefs_dir());
        if self.watcher_attached.load(Ordering::Acquire) {
            let cache = self
                .dag_cache
                .read()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if let Some(snap) = &cache.beliefs_snapshot
                && snap.generation == gen_before
                && snap.beliefs_dir == dir_stamp
            {
                return Ok(Arc::clone(&snap.records));
            }
        }

        let files = list_md_files_with_stamps(&self.beliefs_dir())?;
        {
            let cache = self
                .dag_cache
                .read()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if let Some(snap) = &cache.beliefs_snapshot
                && files.len() == cache.beliefs.len()
                && files.iter().all(|(p, s)| {
                    s.is_some_and(|st| cache.beliefs.get(p).is_some_and(|(cs, _)| *cs == st))
                })
            {
                return Ok(Arc::clone(&snap.records));
            }
        }

        let mut by_id: BTreeMap<BeliefId, (bool, BeliefRecord)> = BTreeMap::new();
        let mut updates: Vec<(PathBuf, FileStamp, BeliefFileEntries)> = Vec::new();
        {
            let cache = self
                .dag_cache
                .read()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            for (path, stamp) in &files {
                let cached = stamp.and_then(|s| {
                    cache
                        .beliefs
                        .get(path)
                        .filter(|(cs, _)| *cs == s)
                        .map(|(_, entry)| entry)
                });
                let parsed = match cached {
                    Some(Some(entries)) => entries.clone(),
                    Some(None) => continue,
                    None => match Self::parse_belief_file(path) {
                        Ok(entries) => {
                            if let Some(s) = *stamp {
                                updates.push((path.clone(), s, Some(entries.clone())));
                            }
                            entries
                        }
                        Err(_) => {
                            if let Some(s) = *stamp {
                                updates.push((path.clone(), s, None));
                            }
                            continue;
                        }
                    },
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
        }

        let records = Arc::new(by_id.into_values().map(|(_, r)| r).collect::<Vec<_>>());
        let all_stamped = files.iter().all(|(_, s)| s.is_some());
        let mut cache = self
            .dag_cache
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        for (path, stamp, entry) in updates {
            cache.beliefs.insert(path, (stamp, entry));
        }
        if cache.beliefs.len() > files.len() {
            let live: BTreeSet<&PathBuf> = files.iter().map(|(p, _)| p).collect();
            cache.beliefs.retain(|p, _| live.contains(p));
        }
        if all_stamped
            && cache.beliefs.len() == files.len()
            && self.external_generation.load(Ordering::Acquire) == gen_before
        {
            cache.beliefs_snapshot = Some(BeliefsSnapshot {
                beliefs_dir: dir_stamp,
                generation: gen_before,
                records: Arc::clone(&records),
            });
        } else {
            cache.beliefs_snapshot = None;
        }
        Ok(records)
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
        let status = match belief.status {
            BeliefStatus::ActiveMisconception => "active misconception",
            BeliefStatus::VerifiedMentalModel => "verified mental model",
            BeliefStatus::Resolved => "resolved",
        };
        let body = format!(
            "# Belief\n\n{}\n\n## Reasoning pattern\n\n{}\n\n## Status\n\n{status}\n",
            belief.proposition, belief.reasoning_pattern
        );
        let doc = render_frontmatter_doc(belief, &body, &path)?;
        atomic_write(&path, doc.as_bytes())?;
        if let Ok(mut cache) = self.dag_cache.write() {
            if let Some(stamp) = FileStamp::of_path(&path) {
                cache
                    .beliefs
                    .insert(path, (stamp, Some(vec![(true, belief.clone())])));
            } else {
                cache.beliefs.remove(&path);
            }
            cache.beliefs_snapshot = None;
        }
        Ok(())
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
