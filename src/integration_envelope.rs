//! Phase 40: deny-by-default integration governance.
//!
//! This module describes whether caller-supplied competitive context may be
//! carried alongside a report. It does not attach anything to `Planner`, alter
//! plan ordering, select routes, or change safety gates.

use thiserror::Error;

/// Schema version for [`IntegrationSourceManifest`].
pub const INTEGRATION_MANIFEST_SCHEMA_VERSION: u32 = 1;

/// The only integration modes currently supported by the safe envelope.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum IntegrationMode {
    /// Do not carry competitive context.
    Disabled,
    /// Carry audit metadata for display or logging only.
    AuditOnly,
}

/// Deny-by-default policy for future network, retrieval, ranking, and
/// portfolio sidecars.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct IntegrationPolicy {
    mode: IntegrationMode,
}

/// Caller-supplied identity and provenance for an integration-sidecar input.
/// The digest is opaque: callers choose and document its digest algorithm.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct IntegrationSourceManifest {
    pub schema_version: u32,
    pub source_id: String,
    pub license: String,
    pub dataset_version: String,
    pub content_digest: String,
}

/// A non-mutating sidecar envelope combining an integration policy and its
/// caller-supplied provenance. It is suitable for display or logging only.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct IntegrationAuditEnvelope {
    pub policy: IntegrationPolicy,
    pub source: IntegrationSourceManifest,
}

impl IntegrationAuditEnvelope {
    /// Builds an envelope only for the explicit audit-only policy.
    pub fn new(
        policy: IntegrationPolicy,
        source: IntegrationSourceManifest,
    ) -> Result<Self, IntegrationEnvelopeError> {
        if !policy.allows_audit_context() {
            return Err(IntegrationEnvelopeError::AuditOnlyPolicyRequired);
        }
        source.validate()?;
        Ok(Self { policy, source })
    }

    /// Re-checks a deserialized envelope before it is displayed or logged.
    pub fn validate(&self) -> Result<(), IntegrationEnvelopeError> {
        if !self.policy.allows_audit_context() {
            return Err(IntegrationEnvelopeError::AuditOnlyPolicyRequired);
        }
        self.source.validate()?;
        Ok(())
    }
}

#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum IntegrationEnvelopeError {
    #[error("audit-only integration policy is required")]
    AuditOnlyPolicyRequired,
    #[error(transparent)]
    InvalidSource(#[from] IntegrationManifestError),
}

impl IntegrationSourceManifest {
    pub fn new(
        source_id: String,
        license: String,
        dataset_version: String,
        content_digest: String,
    ) -> Result<Self, IntegrationManifestError> {
        let manifest = Self {
            schema_version: INTEGRATION_MANIFEST_SCHEMA_VERSION,
            source_id,
            license,
            dataset_version,
            content_digest,
        };
        manifest.validate()?;
        Ok(manifest)
    }

    /// Re-checks the manifest after deserialization.
    pub fn validate(&self) -> Result<(), IntegrationManifestError> {
        if self.schema_version != INTEGRATION_MANIFEST_SCHEMA_VERSION {
            return Err(IntegrationManifestError::UnsupportedSchemaVersion(
                self.schema_version,
            ));
        }
        for (field, value) in [
            ("source_id", &self.source_id),
            ("license", &self.license),
            ("dataset_version", &self.dataset_version),
            ("content_digest", &self.content_digest),
        ] {
            if value.trim().is_empty() {
                return Err(IntegrationManifestError::BlankField(field));
            }
        }
        Ok(())
    }
}

#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum IntegrationManifestError {
    #[error("unsupported integration manifest schema version: {0}")]
    UnsupportedSchemaVersion(u32),
    #[error("integration manifest field must not be blank: {0}")]
    BlankField(&'static str),
}

impl Default for IntegrationPolicy {
    fn default() -> Self {
        Self::disabled()
    }
}

impl IntegrationPolicy {
    /// Creates the default policy. No competitive context is accepted.
    pub const fn disabled() -> Self {
        Self {
            mode: IntegrationMode::Disabled,
        }
    }

    /// Creates the non-mutating audit policy.
    pub const fn audit_only() -> Self {
        Self {
            mode: IntegrationMode::AuditOnly,
        }
    }

    pub const fn mode(self) -> IntegrationMode {
        self.mode
    }

    pub const fn allows_audit_context(self) -> bool {
        matches!(self.mode, IntegrationMode::AuditOnly)
    }

    /// Always false in this envelope. Route selection and plan mutation need
    /// a future, separately reviewed integration contract.
    pub const fn allows_plan_mutation(self) -> bool {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn policy_is_deny_by_default() {
        let policy = IntegrationPolicy::default();
        assert_eq!(policy.mode(), IntegrationMode::Disabled);
        assert!(!policy.allows_audit_context());
        assert!(!policy.allows_plan_mutation());
    }

    #[test]
    fn audit_only_never_allows_plan_mutation() {
        let policy = IntegrationPolicy::audit_only();
        assert!(policy.allows_audit_context());
        assert!(!policy.allows_plan_mutation());
    }

    #[test]
    fn source_manifest_is_versioned_and_requires_provenance() {
        let manifest = IntegrationSourceManifest::new(
            "local-fixture".into(),
            "fixture-only".into(),
            "v1".into(),
            "sha256:abc".into(),
        )
        .unwrap();
        assert_eq!(manifest.schema_version, INTEGRATION_MANIFEST_SCHEMA_VERSION);
        assert!(manifest.validate().is_ok());
        assert_eq!(
            IntegrationSourceManifest {
                source_id: manifest.source_id.clone(),
                license: manifest.license.clone(),
                dataset_version: manifest.dataset_version.clone(),
                content_digest: "".into(),
                ..manifest
            }
            .validate(),
            Err(IntegrationManifestError::BlankField("content_digest"))
        );
    }

    #[test]
    fn audit_envelope_rejects_disabled_policy_and_accepts_valid_source() {
        let source = IntegrationSourceManifest::new(
            "local-fixture".into(),
            "fixture-only".into(),
            "v1".into(),
            "sha256:abc".into(),
        )
        .unwrap();
        assert_eq!(
            IntegrationAuditEnvelope::new(IntegrationPolicy::disabled(), source.clone()),
            Err(IntegrationEnvelopeError::AuditOnlyPolicyRequired)
        );
        let envelope =
            IntegrationAuditEnvelope::new(IntegrationPolicy::audit_only(), source).unwrap();
        assert!(envelope.validate().is_ok());
        assert!(!envelope.policy.allows_plan_mutation());
    }

    #[cfg(feature = "serde")]
    #[test]
    fn audit_envelope_round_trip_rechecks_policy() {
        let source = IntegrationSourceManifest::new(
            "local-fixture".into(),
            "fixture-only".into(),
            "v1".into(),
            "sha256:abc".into(),
        )
        .unwrap();
        let envelope =
            IntegrationAuditEnvelope::new(IntegrationPolicy::audit_only(), source).unwrap();
        let encoded = serde_json::to_string(&envelope).unwrap();
        let decoded: IntegrationAuditEnvelope = serde_json::from_str(&encoded).unwrap();
        assert_eq!(decoded, envelope);

        let mut value: serde_json::Value = serde_json::from_str(&encoded).unwrap();
        value["policy"]["mode"] = serde_json::Value::String("Disabled".into());
        let disabled: IntegrationAuditEnvelope = serde_json::from_value(value).unwrap();
        assert_eq!(
            disabled.validate(),
            Err(IntegrationEnvelopeError::AuditOnlyPolicyRequired)
        );
    }
}
