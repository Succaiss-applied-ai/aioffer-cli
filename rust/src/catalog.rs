use anyhow::{Result, ensure};
use flate2::read::GzDecoder;
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, HashSet},
    io::Read,
};
use url::Url;

#[derive(Clone, Copy, Debug, Default, clap::ValueEnum, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Filter {
    Auto,
    Assisted,
    Unverified,
    Unavailable,
    #[default]
    Actionable,
    All,
}

#[derive(Default, Deserialize)]
#[serde(default)]
pub struct Search {
    pub q: String,
    pub city: String,
    pub offset: usize,
    pub capability: Filter,
}

pub struct Catalog {
    pub jobs: Vec<Value>,
    index: HashMap<String, usize>,
    pub manifest: Value,
}

fn classify(job: &Value) -> Value {
    let valid = Url::parse(job["applicationUrl"].as_str().unwrap_or_default()).is_ok_and(|u| {
        matches!(u.scheme(), "http" | "https") && u.username().is_empty() && u.password().is_none()
    });
    let (kind, label, reason, modes) = match (
        job["availability"].as_str(),
        valid,
        job["loginRequirement"]["status"].as_str(),
    ) {
        (Some("unavailable"), _, _) => (
            "unavailable",
            "暂不可投递",
            "最新公开有效岗位快照未收录，已禁止创建新任务",
            vec![],
        ),
        (_, false, _) => (
            "unavailable",
            "暂不可投递",
            "缺少有效岗位状态或投递地址",
            vec![],
        ),
        (Some("active"), _, Some("not_required")) => (
            "auto",
            "自动投递（免登录）",
            "生产数据标记免登录（not_required / auto_apply），可选择自动或半自动",
            vec!["auto", "assisted"],
        ),
        (Some("active"), _, Some("required")) => (
            "assisted",
            "半自动投递（需本人登录）",
            "生产数据标记需登录（required / login_required），本人登录后由助手填写并逐岗确认提交",
            vec!["assisted"],
        ),
        (Some("active"), _, _) => (
            "unverified",
            "登录要求未知",
            "来源未标注登录要求，暂不分类",
            vec![],
        ),
        _ => (
            "unverified",
            "登录要求未知",
            "缺少有效岗位状态或投递地址",
            vec![],
        ),
    };
    json!({"kind":kind,"label":label,"reason":reason,"allowedModes":modes})
}

impl Catalog {
    pub fn load() -> Result<Self> {
        let raw = include_bytes!("../../data/jobs.json.gz");
        let manifest: Value = serde_json::from_str(include_str!("../../data/manifest.json"))?;
        ensure!(
            manifest["sha256"] == format!("{:x}", Sha256::digest(raw)),
            "岗位快照校验失败"
        );
        let mut bytes = Vec::new();
        GzDecoder::new(&raw[..]).read_to_end(&mut bytes)?;
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Snapshot {
            items: Vec<Value>,
            total: usize,
            exported_at: String,
        }
        let Snapshot {
            items: mut jobs,
            total,
            exported_at,
        } = serde_json::from_slice(&bytes)?;
        drop(bytes);
        ensure!(
            total == jobs.len()
                && manifest["total"] == total
                && manifest["exportedAt"] == exported_at,
            "快照元数据不匹配"
        );
        let mut index = HashMap::new();
        let mut counts = json!({"auto":0,"assisted":0,"unverified":0,"unavailable":0});
        let (mut auto, mut assisted) = (HashSet::new(), HashSet::new());
        for (i, job) in jobs.iter_mut().enumerate() {
            let id = job["jobId"].as_str().unwrap_or_default();
            ensure!(
                !id.is_empty() && index.insert(id.to_owned(), i).is_none(),
                "岗位编号为空或重复"
            );
            job["capability"] = classify(job);
            let kind = job["capability"]["kind"].as_str().unwrap();
            counts[kind] = json!(counts[kind].as_u64().unwrap() + 1);
            let name = job["companyName"].as_str().unwrap_or_default().to_string();
            match kind {
                "auto" => {
                    auto.insert(name);
                }
                "assisted" => {
                    assisted.insert(name);
                }
                _ => {}
            }
        }
        let companies = json!({"auto":auto.len(),"assisted":assisted.len(),"total":auto.union(&assisted).count(),"mixed":auto.intersection(&assisted).count()});
        ensure!(
            manifest["companyCounts"] == companies && manifest["capabilityCounts"] == counts,
            "岗位分类与清单不符"
        );
        Ok(Self {
            jobs,
            index,
            manifest,
        })
    }
    pub fn get(&self, id: &str) -> Option<&Value> {
        self.index.get(id).map(|i| &self.jobs[*i])
    }
    pub fn search(&self, s: &Search, limit: usize) -> Value {
        let q = s.q.to_lowercase();
        let terms: Vec<_> = q.split_whitespace().collect();
        let mut total = 0;
        let mut items = Vec::new();
        for j in &self.jobs {
            let k = j["capability"]["kind"].as_str().unwrap();
            let matches = match s.capability {
                Filter::All => true,
                Filter::Actionable => matches!(k, "auto" | "assisted"),
                Filter::Auto => k == "auto",
                Filter::Assisted => k == "assisted",
                Filter::Unverified => k == "unverified",
                Filter::Unavailable => k == "unavailable",
            };
            if !matches
                || (!s.city.is_empty()
                    && !j["locations"].as_array().is_some_and(|a| {
                        a.iter()
                            .any(|c| c.as_str().is_some_and(|v| v.contains(&s.city)))
                    }))
            {
                continue;
            }
            if !terms.is_empty() {
                let text = ["title", "companyName", "description"]
                    .map(|key| j[key].as_str().unwrap_or_default())
                    .join(" ")
                    .to_lowercase();
                if !terms.iter().all(|t| text.contains(t)) {
                    continue;
                }
            }
            if total >= s.offset && items.len() < limit {
                items.push(j)
            }
            total += 1;
        }
        json!({"total":total,"items":items,"snapshotTotal":self.jobs.len(),"exportedAt":self.manifest["exportedAt"],"capabilityCounts":self.manifest["capabilityCounts"],"companyCounts":self.manifest["companyCounts"]})
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn unsafe_urls_never_allow_submission() {
        for u in [
            "javascript:alert(1)",
            "https://guest@invalid.test",
            "file:///tmp/a",
            "",
        ] {
            assert_eq!(
                classify(
                    &json!({"availability":"active","loginRequirement":{"status":"not_required"},"applicationUrl":u})
                )["allowedModes"],
                json!([])
            );
        }
    }
    #[test]
    fn snapshot_and_pagination() {
        let c = Catalog::load().unwrap();
        let mut s = Search::default();
        let first = c.search(&s, 2);
        assert_eq!(first["total"], 27296);
        s.offset = 1;
        assert_eq!(c.search(&s, 1)["items"][0], first["items"][1]);
        s.capability = Filter::Auto;
        assert_eq!(c.search(&s, 1)["total"], 86);
    }
}
