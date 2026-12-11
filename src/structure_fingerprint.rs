//! Phase 41: a caller-supplied, opaque structure-fingerprint boundary.
//!
//! This module does not parse structures, infer symmetry or polymorph identity,
//! calculate properties, or rank materials. It validates only an upstream
//! representation and its provenance for future retrieval work.

use crate::integration_envelope::IntegrationSourceManifest;
use std::collections::BTreeMap;
use thiserror::Error;

#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct StructureFingerprintRecord {
    pub material_id: String,
    pub representation: String,
    pub fingerprint: String,
    pub source: IntegrationSourceManifest,
}

impl StructureFingerprintRecord {
    pub fn new(
        material_id: String,
        representation: String,
        fingerprint: String,
        source: IntegrationSourceManifest,
    ) -> Result<Self, StructureFingerprintError> {
        let record = Self {
            material_id,
            representation,
            fingerprint,
            source,
        };
        record.validate()?;
        Ok(record)
    }

    pub fn validate(&self) -> Result<(), StructureFingerprintError> {
        check_nonblank(&self.material_id, "material_id")?;
        check_nonblank(&self.representation, "representation")?;
        check_nonblank(&self.fingerprint, "fingerprint")?;
        self.source
            .validate()
            .map_err(StructureFingerprintError::InvalidSource)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct StructureFingerprintCollection {
    pub records: Vec<StructureFingerprintRecord>,
}

impl StructureFingerprintCollection {
    pub fn new(
        mut records: Vec<StructureFingerprintRecord>,
    ) -> Result<Self, StructureFingerprintError> {
        for record in &records {
            record.validate()?;
        }
        records.sort_by(|left, right| {
            left.material_id
                .cmp(&right.material_id)
                .then_with(|| left.representation.cmp(&right.representation))
                .then_with(|| left.fingerprint.cmp(&right.fingerprint))
        });
        for pair in records.windows(2) {
            if pair[0].material_id == pair[1].material_id {
                return Err(StructureFingerprintError::DuplicateMaterialId(
                    pair[0].material_id.clone(),
                ));
            }
        }
        Ok(Self { records })
    }

    /// Returns identical opaque fingerprints attached to different materials.
    pub fn collision_audit(&self) -> Vec<StructureFingerprintCollision> {
        let mut by_key: BTreeMap<(&str, &str), Vec<&str>> = BTreeMap::new();
        for record in &self.records {
            by_key
                .entry((&record.representation, &record.fingerprint))
                .or_default()
                .push(&record.material_id);
        }
        by_key
            .into_iter()
            .filter_map(|((representation, fingerprint), mut ids)| {
                if ids.len() < 2 {
                    return None;
                }
                ids.sort_unstable();
                Some(StructureFingerprintCollision {
                    representation: representation.to_owned(),
                    fingerprint: fingerprint.to_owned(),
                    material_ids: ids.into_iter().map(str::to_owned).collect(),
                })
            })
            .collect()
    }

    /// Returns exact matches within one named representation only.
    ///
    /// This is an identity/audit lookup, not a similarity operation. It never
    /// compares values across representations and never resolves collisions.
    pub fn exact_match_ids(
        &self,
        representation: &str,
        fingerprint: &str,
    ) -> Result<Vec<String>, StructureFingerprintError> {
        check_nonblank(representation, "representation")?;
        check_nonblank(fingerprint, "fingerprint")?;
        Ok(self
            .records
            .iter()
            .filter(|record| {
                record.representation == representation && record.fingerprint == fingerprint
            })
            .map(|record| record.material_id.clone())
            .collect())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct StructureFingerprintCollision {
    pub representation: String,
    pub fingerprint: String,
    pub material_ids: Vec<String>,
}

#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum StructureFingerprintError {
    #[error("structure fingerprint field must not be blank: {0}")]
    BlankField(&'static str),
    #[error("structure fingerprint material id is duplicated: {0}")]
    DuplicateMaterialId(String),
    #[error("invalid structure fingerprint source manifest: {0}")]
    InvalidSource(crate::integration_envelope::IntegrationManifestError),
}

fn check_nonblank(value: &str, field: &'static str) -> Result<(), StructureFingerprintError> {
    if value.trim().is_empty() {
        Err(StructureFingerprintError::BlankField(field))
    } else {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn source() -> IntegrationSourceManifest {
        IntegrationSourceManifest::new(
            "fixture".into(),
            "CC-BY-4.0".into(),
            "2026-09".into(),
            "sha256:abc".into(),
        )
        .unwrap()
    }
    fn record(id: &str, fingerprint: &str) -> StructureFingerprintRecord {
        StructureFingerprintRecord::new(id.into(), "opaque-v1".into(), fingerprint.into(), source())
            .unwrap()
    }

    #[test]
    fn collection_is_sorted_and_audits_collisions() {
        let collection = StructureFingerprintCollection::new(vec![
            record("zeta", "same"),
            record("alpha", "same"),
            record("unique", "other"),
        ])
        .unwrap();
        assert_eq!(collection.records[0].material_id, "alpha");
        assert_eq!(
            collection.collision_audit()[0].material_ids,
            ["alpha", "zeta"]
        );
    }

    #[test]
    fn blank_and_duplicate_records_are_rejected() {
        let mut blank = record("x", "fp");
        blank.representation.clear();
        assert_eq!(
            blank.validate(),
            Err(StructureFingerprintError::BlankField("representation"))
        );
        assert_eq!(
            StructureFingerprintCollection::new(vec![record("x", "a"), record("x", "b")]),
            Err(StructureFingerprintError::DuplicateMaterialId("x".into()))
        );
    }

    #[test]
    fn exact_lookup_is_representation_scoped_and_deterministic() {
        let collection = StructureFingerprintCollection::new(vec![
            record("zeta", "same"),
            record("alpha", "same"),
        ])
        .unwrap();
        assert_eq!(
            collection.exact_match_ids("opaque-v1", "same").unwrap(),
            ["alpha", "zeta"]
        );
        assert!(
            collection
                .exact_match_ids("other-v1", "same")
                .unwrap()
                .is_empty()
        );
    }

    #[cfg(feature = "serde")]
    #[test]
    fn serde_roundtrip_preserves_opaque_record() {
        let collection = StructureFingerprintCollection::new(vec![record("alpha", "fp")]).unwrap();
        let encoded = serde_json::to_string(&collection).unwrap();
        assert_eq!(
            serde_json::from_str::<StructureFingerprintCollection>(&encoded).unwrap(),
            collection
        );
    }
}
