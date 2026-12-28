//! ACTIVITY / GITHUB / GITEA · LAST 7 DAYS heatmaps.
//!
//! All three are 7 local days × 24 hours = 168 cells, oldest day first, hour 0
//! first within a day. Day starts are local-midnight epoch ms computed DST-safe
//! (a 23- or 25-hour day still has 24 cells; see `history-time.ts`).

use std::collections::BTreeMap;

use serde::de::{self, SeqAccess, Visitor};
use serde::ser::SerializeTuple;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::serde_util::null_default;
use crate::EpochMs;

pub const HEATMAP_DAYS: usize = 7;
pub const HEATMAP_HOURS: usize = 24;
pub const HEATMAP_CELLS: usize = HEATMAP_DAYS * HEATMAP_HOURS;

/// `snapshot.ai.heatmap`: prompts per hour, split by provider.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ActivityHeatmap {
    /// First day start (epoch ms).
    pub start: EpochMs,
    /// The 7 local day starts (epoch ms).
    #[serde(deserialize_with = "null_default")]
    pub days: Vec<EpochMs>,
    /// 168 cells: `[total, {provider: n}]`.
    #[serde(deserialize_with = "null_default")]
    pub cells: Vec<HeatCell>,
}

/// `[n, {provider: count}]`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HeatCell {
    pub total: u32,
    pub by_provider: BTreeMap<String, u32>,
}

/// GitHub (`gh api`) or Gitea (`tea`) contributions heatmap.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ForgeHeatmap {
    /// `ok`, `missing`, `error`, `stale`, `loading`...
    pub state: String,
    pub login: String,
    pub fetched_at: EpochMs,
    /// `complete` or `partial`.
    pub coverage: String,
    pub covered_from: EpochMs,
    pub error: String,
    #[serde(deserialize_with = "null_default")]
    pub days: Vec<EpochMs>,
    /// 168 cells: `[total, {kind: n}, {repo: n}]`.
    #[serde(deserialize_with = "null_default")]
    pub cells: Vec<ForgeCell>,
    /// Week totals per event kind (`commit`, `pr`, `review`, `issue`,
    /// `comment`, `other`; Gitea uses `push` instead of `commit`).
    #[serde(deserialize_with = "null_default")]
    pub counts: BTreeMap<String, WeekCount>,
}

pub type GitHubHeatmap = ForgeHeatmap;
pub type GiteaHeatmap = ForgeHeatmap;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct WeekCount {
    pub week: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub today: Option<u32>,
}

/// `[n, {kind: count}, {repo: count}]`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ForgeCell {
    pub total: u32,
    pub by_kind: BTreeMap<String, u32>,
    pub by_repo: BTreeMap<String, u32>,
}

// ---- tuple (de)serialization -------------------------------------------------

impl Serialize for HeatCell {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        let mut t = s.serialize_tuple(2)?;
        t.serialize_element(&self.total)?;
        t.serialize_element(&self.by_provider)?;
        t.end()
    }
}

impl Serialize for ForgeCell {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        let mut t = s.serialize_tuple(3)?;
        t.serialize_element(&self.total)?;
        t.serialize_element(&self.by_kind)?;
        t.serialize_element(&self.by_repo)?;
        t.end()
    }
}

fn num_u32(v: &serde_json::Value) -> u32 {
    v.as_f64().map(|f| f.max(0.0) as u32).unwrap_or(0)
}

fn count_map(v: Option<serde_json::Value>) -> BTreeMap<String, u32> {
    match v {
        Some(serde_json::Value::Object(m)) => m.iter().map(|(k, v)| (k.clone(), num_u32(v))).collect(),
        _ => BTreeMap::new(),
    }
}

struct CellVisitor<const N: usize>;

impl<'de, const N: usize> Visitor<'de> for CellVisitor<N> {
    type Value = (u32, BTreeMap<String, u32>, BTreeMap<String, u32>);
    fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(f, "a heatmap cell array [n, {{..}}{}]", if N == 3 { ", {..}" } else { "" })
    }
    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
        let total: Option<serde_json::Value> = seq.next_element()?;
        let a: Option<serde_json::Value> = seq.next_element()?;
        let b: Option<serde_json::Value> = seq.next_element()?;
        while seq.next_element::<de::IgnoredAny>()?.is_some() {}
        Ok((total.as_ref().map(num_u32).unwrap_or(0), count_map(a), count_map(b)))
    }
    fn visit_u64<E: de::Error>(self, v: u64) -> Result<Self::Value, E> {
        Ok((v as u32, BTreeMap::new(), BTreeMap::new()))
    }
    fn visit_f64<E: de::Error>(self, v: f64) -> Result<Self::Value, E> {
        Ok((v.max(0.0) as u32, BTreeMap::new(), BTreeMap::new()))
    }
    fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> {
        Ok((0, BTreeMap::new(), BTreeMap::new()))
    }
}

impl<'de> Deserialize<'de> for HeatCell {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let (total, by_provider, _) = d.deserialize_any(CellVisitor::<2>)?;
        Ok(Self { total, by_provider })
    }
}

impl<'de> Deserialize<'de> for ForgeCell {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let (total, by_kind, by_repo) = d.deserialize_any(CellVisitor::<3>)?;
        Ok(Self { total, by_kind, by_repo })
    }
}

/// Cell index for (day 0..7, hour 0..24), or `None` when out of range.
pub fn cell_index(day: usize, hour: usize) -> Option<usize> {
    (day < HEATMAP_DAYS && hour < HEATMAP_HOURS).then_some(day * HEATMAP_HOURS + hour)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cells_roundtrip_ts_shape() {
        let a: HeatCell = serde_json::from_str(r#"[3,{"claude":2,"codex":1}]"#).unwrap();
        assert_eq!(a.total, 3);
        assert_eq!(a.by_provider["claude"], 2);
        assert_eq!(serde_json::to_string(&a).unwrap(), r#"[3,{"claude":2,"codex":1}]"#);
        let f: ForgeCell = serde_json::from_str(r#"[1,{"commit":1},{"o/r":1}]"#).unwrap();
        assert_eq!(f.by_repo["o/r"], 1);
        let z: HeatCell = serde_json::from_str("null").unwrap();
        assert_eq!(z.total, 0);
        assert_eq!(cell_index(6, 23), Some(167));
        assert_eq!(cell_index(7, 0), None);
    }
}
