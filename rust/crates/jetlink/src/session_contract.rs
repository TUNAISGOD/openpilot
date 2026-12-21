//! One immutable graph/wire contract per connected session.
use crate::{contract, model_spec::ModelSpec, px420_wire::Profile, wire::Version, Error};
use serde_json::Value;
#[derive(Clone, Debug)]
pub struct SessionContract {
    pub spec: ModelSpec,
    pub version: Version,
    pub grid8: Option<Profile>,
    raw: Value,
    packed: usize,
}
impl SessionContract {
    pub fn native_default() -> &'static Self {
        static NATIVE: std::sync::LazyLock<SessionContract> = std::sync::LazyLock::new(|| {
            SessionContract::native_legacy().expect("embedded native contract validated")
        });
        &NATIVE
    }
    pub fn native_legacy() -> Result<Self, Error> {
        Self::parse(contract::contract()?, Version::V2)
    }
    pub fn parse(raw: Value, version: Version) -> Result<Self, Error> {
        Self::negotiated(raw, version, None)
    }
    /// Never read the policy from a model sidecar. Only the Jetson HELLO
    /// and the corresponding owner handshake may select this layout.
    pub(crate) fn negotiated(
        raw: Value,
        version: Version,
        grid8: Option<Profile>,
    ) -> Result<Self, Error> {
        let spec = ModelSpec::parse(&serde_json::to_vec(&raw)?)?;
        if grid8.is_some() != (spec.sha256 == crate::px420_wire::MODEL_SHA) {
            return Err(Error::Contract("missing or misplaced Grid8 policy"));
        }
        // The native contract keeps its historic v2 layout. Approved Orin
        // navigation models use the same local scalar layout as v3.
        let packed = if let Some(profile) = grid8 {
            if version != Version::V2 || raw != serde_json::to_value(crate::parallax::spec()?)? {
                return Err(Error::Contract("Grid8 graph or protocol mismatch"));
            }
            profile.packed_count()
        } else if version == Version::V2 && raw == contract::contract()? {
            contract::PACKED_FLOATS
        } else {
            spec.packed_count(version)?
        };
        Ok(Self {
            spec,
            version,
            grid8,
            raw,
            packed,
        })
    }
    pub fn raw(&self) -> &Value {
        &self.raw
    }
    pub fn packed_count(&self) -> usize {
        self.packed
    }
    /// The floats of a frame with nothing to say, for the warm-up: zeros, but
    /// the extra inputs as every frame on the road has them.
    pub fn resting_packed(&self) -> Result<Vec<f32>, Error> {
        let extra = self.spec.extra_floats()?;
        let mut packed = vec![0.; self.packed.saturating_sub(extra.len())];
        packed.extend_from_slice(&extra);
        Ok(packed)
    }
    pub fn check_input(&self, warped: &[u8], packed: &[f32]) -> Result<(), Error> {
        if warped.len() != contract::WARPED_BYTES
            || packed.len() != self.packed
            || !packed.iter().all(|v| v.is_finite())
        {
            return Err(Error::Contract("session input shape/finite"));
        }
        Ok(())
    }
    pub fn check_output(&self, output: &[f32]) -> Result<(), Error> {
        if output.len() != self.spec.reply_count()? || !output.iter().all(|v| v.is_finite()) {
            return Err(Error::Contract("session output shape/finite"));
        }
        Ok(())
    }
}
