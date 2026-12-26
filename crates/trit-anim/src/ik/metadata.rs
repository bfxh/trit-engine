//! `IkMetadata` record and its impl.
//!
//! Split out of `ik.rs` in round 107; same code, own module.

use super::*;

/// A list of IK chain descriptions with validation and deterministic text
/// serialization.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct IkMetadata {
    /// Chains in stored (registration) order.
    pub chains: Vec<IkChain>,
}

impl IkMetadata {
    /// Creates empty metadata with no chains.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// All chains in stored order.
    #[must_use]
    pub fn chains(&self) -> &[IkChain] {
        &self.chains
    }

    /// Validates and appends a chain at the end of the list.
    ///
    /// # Errors
    ///
    /// - Chain validation errors from [`IkChain::validate`].
    /// - [`AnimError::InvalidIk`]: another chain already uses the same name.
    /// - [`AnimError::LimitExceeded`]: more than [`MAX_IK_CHAINS`] chains or
    ///   more than [`MAX_IK_JOINTS`] joints in total.
    ///
    /// All checks happen before insertion, so a failed call leaves the
    /// metadata unchanged.
    pub fn add_chain(&mut self, chain: IkChain) -> Result<(), AnimError> {
        chain.validate()?;
        if self
            .chains
            .iter()
            .any(|existing| existing.name == chain.name)
        {
            return Err(AnimError::InvalidIk(format!(
                "duplicate IK chain name {:?}",
                chain.name
            )));
        }
        if self.chains.len() >= MAX_IK_CHAINS {
            return Err(AnimError::LimitExceeded {
                what: "IK chains",
                limit: MAX_IK_CHAINS,
                actual: self.chains.len() + 1,
            });
        }
        let total = self.total_joints().saturating_add(chain.joints.len());
        if total > MAX_IK_JOINTS {
            return Err(AnimError::LimitExceeded {
                what: "IK joints",
                limit: MAX_IK_JOINTS,
                actual: total,
            });
        }
        self.chains.push(chain);
        Ok(())
    }

    /// Removes and returns the chain named `name`, if any. Remaining chains
    /// keep their order.
    pub fn remove_chain(&mut self, name: &str) -> Option<IkChain> {
        let index = self.chains.iter().position(|chain| chain.name == name)?;
        Some(self.chains.remove(index))
    }

    /// Looks up a chain by name.
    #[must_use]
    pub fn get(&self, name: &str) -> Option<&IkChain> {
        self.chains.iter().find(|chain| chain.name == name)
    }

    /// Number of chains.
    #[must_use]
    pub fn len(&self) -> usize {
        self.chains.len()
    }

    /// Whether there are no chains.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.chains.is_empty()
    }

    /// Total number of joints across all chains (saturating).
    #[must_use]
    pub fn total_joints(&self) -> usize {
        self.chains
            .iter()
            .fold(0usize, |sum, chain| sum.saturating_add(chain.joints.len()))
    }

    /// Re-checks every rule of the metadata: chain count, total joints,
    /// duplicate names and every chain's own rules.
    pub fn validate(&self) -> Result<(), AnimError> {
        if self.chains.len() > MAX_IK_CHAINS {
            return Err(AnimError::LimitExceeded {
                what: "IK chains",
                limit: MAX_IK_CHAINS,
                actual: self.chains.len(),
            });
        }
        let total = self.total_joints();
        if total > MAX_IK_JOINTS {
            return Err(AnimError::LimitExceeded {
                what: "IK joints",
                limit: MAX_IK_JOINTS,
                actual: total,
            });
        }
        let mut names: BTreeSet<&str> = BTreeSet::new();
        for chain in &self.chains {
            chain.validate()?;
            if !names.insert(chain.name.as_str()) {
                return Err(AnimError::InvalidIk(format!(
                    "duplicate IK chain name {:?}",
                    chain.name
                )));
            }
        }
        Ok(())
    }

    /// Validates the metadata and checks that every referenced entity exists
    /// in `scene`.
    ///
    /// The hierarchy is not inspected; use
    /// [`IkMetadata::validate_scene_hierarchy`] for the optional ancestor
    /// checks.
    ///
    /// # Errors
    ///
    /// - Metadata validation errors from [`IkMetadata::validate`].
    /// - [`AnimError::InvalidIk`]: a chain references an entity that is not
    ///   present in `scene`.
    pub fn validate_scene(&self, scene: &Scene) -> Result<(), AnimError> {
        self.validate()?;
        for chain in &self.chains {
            ensure_entity(scene, chain, chain.root, "root")?;
            for &joint in &chain.joints {
                ensure_entity(scene, chain, joint, "joint")?;
            }
            ensure_entity(scene, chain, chain.effector, "effector")?;
            if let Some(pole) = chain.pole {
                ensure_entity(scene, chain, pole, "pole")?;
            }
        }
        Ok(())
    }

    /// Validates the metadata, checks that every referenced entity exists in
    /// `scene` (like [`IkMetadata::validate_scene`]) and additionally checks
    /// the joint hierarchy:
    ///
    /// - `root` must be the first joint itself or an ancestor of it along
    ///   `Scene::parent` links;
    /// - every joint `joints[i]` must be an ancestor of `joints[i + 1]` along
    ///   `Scene::parent` links (intermediate entities are allowed).
    ///
    /// # Errors
    ///
    /// - Scene/metadata errors from [`IkMetadata::validate_scene`].
    /// - [`AnimError::InvalidIk`]: a hierarchy rule is violated (the message
    ///   names the chain and the two entities).
    pub fn validate_scene_hierarchy(&self, scene: &Scene) -> Result<(), AnimError> {
        self.validate_scene(scene)?;
        for chain in &self.chains {
            let Some(first) = chain.joints.first() else {
                continue;
            };
            if !is_ancestor_or_self(scene, chain.root, *first) {
                return Err(AnimError::InvalidIk(format!(
                    "chain {:?}: root {} is not an ancestor of first joint {first}",
                    chain.name, chain.root
                )));
            }
            for pair in chain.joints.windows(2) {
                let (Some(ancestor), Some(descendant)) = (pair.first(), pair.get(1)) else {
                    continue;
                };
                if !is_ancestor_or_self(scene, *ancestor, *descendant) {
                    return Err(AnimError::InvalidIk(format!(
                        "chain {:?}: joint {ancestor} is not an ancestor of joint {descendant}",
                        chain.name
                    )));
                }
            }
        }
        Ok(())
    }

    /// Serializes the metadata deterministically as `trit-anim-ik 1` text.
    ///
    /// Chains are written in stored order and the output always ends with a
    /// newline. This method cannot fail; use [`IkMetadata::try_to_text`] to
    /// enforce [`MAX_IK_TEXT_BYTES`].
    #[must_use]
    pub fn to_text(&self) -> String {
        let mut out = String::new();
        out.push_str(IK_HEADER);
        out.push('\n');
        for chain in &self.chains {
            out.push_str("chain ");
            push_escaped_string(&chain.name, &mut out);
            out.push('\n');
            let _ = writeln!(out, "root {}", chain.root);
            let _ = writeln!(out, "effector {}", chain.effector);
            match chain.pole {
                Some(pole) => {
                    let _ = writeln!(out, "pole {pole}");
                }
                None => out.push_str("pole none\n"),
            }
            let _ = writeln!(out, "weight {}", canonical_f32(chain.weight));
            let _ = writeln!(out, "iterations {}", chain.iterations);
            let _ = writeln!(out, "tolerance_mm {}", chain.tolerance_mm);
            out.push_str("joints");
            for joint in &chain.joints {
                let _ = write!(out, " {joint}");
            }
            out.push_str("\nend\n");
        }
        out
    }

    /// Like [`IkMetadata::to_text`], but rejects output larger than
    /// [`MAX_IK_TEXT_BYTES`].
    pub fn try_to_text(&self) -> Result<String, AnimError> {
        let text = self.to_text();
        if text.len() > MAX_IK_TEXT_BYTES {
            return Err(AnimError::TextTooLarge {
                bytes: text.len(),
                limit: MAX_IK_TEXT_BYTES,
            });
        }
        Ok(text)
    }

    /// Parses `trit-anim-ik 1` text strictly.
    ///
    /// Every metadata and chain rule plus the canonical grammar is enforced;
    /// failures report a 1-based line number (or 0 for document-wide
    /// failures) and never return partial metadata.
    pub fn from_text(text: &str) -> Result<IkMetadata, AnimError> {
        let lines = document_lines_with_limit(text, MAX_IK_TEXT_BYTES)?;
        if lines.first().copied() != Some(IK_HEADER) {
            return Err(parse_error(1, format!("expected header {IK_HEADER:?}")));
        }
        let mut metadata = IkMetadata::new();
        let mut index = 1usize;
        while index < lines.len() {
            let chain_line = index + 1;
            let tokens = split_tokens(lines[index], chain_line)?;
            if tokens.len() != 2 || tokens.first().copied() != Some("chain") {
                return Err(parse_error(
                    chain_line,
                    format!("expected `chain \"<name>\"`, found {:?}", lines[index]),
                ));
            }
            let name = parse_name_token(tokens[1], chain_line, "IK chain name")?;
            index += 1;

            let root = parse_entity_field(&lines, &mut index, "root", chain_line)?;
            let effector = parse_entity_field(&lines, &mut index, "effector", chain_line)?;
            let pole = parse_pole_field(&lines, &mut index, chain_line)?;
            let weight = parse_f32_field(&lines, &mut index, "weight", chain_line)?;
            let iterations = parse_iterations_field(&lines, &mut index, chain_line)?;
            let tolerance_mm = parse_tolerance_field(&lines, &mut index, chain_line)?;
            let joints = parse_joints_field(&lines, &mut index, chain_line)?;

            let (end_line, end_text) = take_line(&lines, &mut index, chain_line)?;
            if end_text != "end" {
                return Err(parse_error(
                    end_line,
                    format!("expected `end`, found {end_text:?}"),
                ));
            }

            let chain = IkChain {
                name,
                root,
                joints,
                effector,
                pole,
                weight,
                iterations,
                tolerance_mm,
            };
            metadata
                .add_chain(chain)
                .map_err(|error| parse_error(chain_line, error.to_string()))?;
        }
        Ok(metadata)
    }
}
