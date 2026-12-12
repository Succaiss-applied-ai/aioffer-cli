use crate::{
    server::App,
    store::{now, sha, valid_id},
};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::HashSet;

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct Input {
    mode: String,
    device_id: String,
    version_id: String,
    job_ids: Vec<String>,
    #[serde(default)]
    allow_automatic_final_submit: bool,
    #[serde(default)]
    allow_consent_click: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    retry_of: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    idempotency_key: Option<String>,
    #[serde(default)]
    confirmed_by_user: bool,
}
impl Input {
    fn validate(&self, submit: bool) -> Result<()> {
        ensure!(
            matches!(self.mode.as_str(), "auto" | "assisted")
                && !self.device_id.is_empty()
                && valid_id(&self.version_id),
            "请检查模式、设备和资料"
        );
        ensure!(
            (1..=100).contains(&self.job_ids.len()),
            "请选择 1 到 100 个岗位"
        );
        ensure!(
            self.mode != "assisted" || self.job_ids.len() == 1,
            "半自动模式每次处理一个岗位"
        );
        if submit {
            ensure!(
                self.confirmed_by_user && self.idempotency_key.as_deref().is_some_and(valid_id),
                "必须本人确认并提供有效任务编号"
            );
            ensure!(
                self.mode != "auto" || self.allow_automatic_final_submit,
                "自动模式需单独授权最终提交"
            );
        }
        Ok(())
    }
}

fn retryable(batch: &Value, job: &Value) -> bool {
    batch["tenantId"] == "local"
        && batch["status"] != "cancelled"
        && job["stopRequest"].is_null()
        && job["status"] == "failed"
        && job["reasonCode"] == "login_required"
        && job["localSubmitAuthorizedAt"].is_null()
        && job["localReviewApproval"].is_null()
        && job["receiptCommandId"].is_null()
        && (job.get("localSubmitAuthorizedAt") == Some(&Value::Null)
            || batch["confirmation"]["allowAutomaticFinalSubmit"] == false)
}

impl App {
    pub fn recover(&self) -> Result<()> {
        let mut list = self.store.read("attempts", json!([]))?;
        let mut changed = false;
        for item in list.as_array_mut().context("投递记录格式错误")? {
            if item["state"] == "created" {
                continue;
            }
            let batch = self.gateway.call("find", json!({"id":item["id"]}))?;
            if batch["batchId"].is_string()
                && batch["deviceId"] == item["deviceId"]
                && batch["candidate"]["packageVersion"] == item["versionId"]
            {
                item["batchId"] = batch["batchId"].clone();
                item["state"] = json!("created");
                changed = true;
            }
        }
        if changed {
            self.store.write("attempts", &list)?
        }
        Ok(())
    }
    fn batch(&self, attempt: &Value) -> Result<Value> {
        if let Some(id) = attempt["batchId"].as_str() {
            self.gateway.call("get", json!({"id":id}))
        } else {
            Ok(Value::Null)
        }
    }
    pub fn history(&self) -> Result<Value> {
        let list = self.store.read("attempts", json!([]))?;
        let entries = list.as_array().context("投递记录格式错误")?;
        let mut out = vec![];
        for (i, entry) in entries.iter().enumerate() {
            let batch = self.batch(entry)?;
            let mut row = entry.clone();
            row.as_object_mut()
                .context("投递记录格式错误")?
                .remove("payload");
            let retry: Vec<_> = batch["jobs"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|j| {
                    retryable(&batch, j)
                        && !entries[i + 1..].iter().any(|r| {
                            r["jobIds"]
                                .as_array()
                                .is_some_and(|a| a.contains(&j["jobId"]))
                        })
                })
                .map(|j| &j["jobId"])
                .collect();
            row["retryableLoginJobIds"] = json!(retry);
            row["batch"] = batch;
            let mut runs = vec![];
            for id in entry["runIds"].as_array().into_iter().flatten() {
                runs.push(self.gateway.call("run", json!({"id":id}))?);
            }
            row["runs"] = json!(runs);
            out.push(row);
        }
        Ok(Value::Array(out))
    }
    pub fn attempt(&self, body: Value, submit: bool) -> Result<Value> {
        let input: Input = serde_json::from_value(body).context("投递参数错误")?;
        input.validate(submit)?;
        let mut urls = HashSet::new();
        let mut selected = vec![];
        for id in &input.job_ids {
            let job = self.catalog.get(id).context("岗位不存在")?;
            ensure!(urls.insert(&job["applicationUrl"]), "重复岗位或投递链接");
            ensure!(
                job["capability"]["allowedModes"]
                    .as_array()
                    .unwrap()
                    .contains(&json!(input.mode)),
                "该岗位不支持所选投递模式"
            );
            selected.push(job.clone());
        }
        let version = self.store.resume(&input.version_id, true)?;
        if !submit {
            let support = self.gateway.call(
                "support",
                json!({"urls":selected.iter().map(|j|&j["applicationUrl"]).collect::<Vec<_>>()}),
            )?;
            for (i, j) in selected.iter_mut().enumerate() {
                j["support"] = support[i].clone()
            }
            return Ok(
                json!({"jobs":selected,"versionId":input.version_id,"mode":input.mode,"resumeName":version["assets"][0]["name"]}),
            );
        }
        let _lock = self.store.writes.lock().unwrap();
        ensure!(
            self.store.read("config", json!({}))?["model"].is_object(),
            "请先配置视觉模型"
        );
        let key = input.idempotency_key.as_ref().unwrap();
        let mut list = self.store.read("attempts", json!([]))?;
        let entries = list.as_array().context("投递记录格式错误")?;
        if let Some(old) = entries.iter().find(|v| v["id"] == *key) {
            ensure!(old["payload"] == json!(input), "幂等键与原请求不一致");
            return Ok(old.clone());
        }
        if let Some(source) = &input.retry_of {
            let old = entries
                .iter()
                .find(|v| v["id"] == *source)
                .context("原任务不存在")?;
            ensure!(
                input.job_ids.len() == 1
                    && old["jobIds"]
                        .as_array()
                        .is_some_and(|a| a.contains(&json!(input.job_ids[0])))
                    && old["mode"] == input.mode
                    && old["deviceId"] == input.device_id
                    && old["versionId"] == input.version_id
                    && old["payload"]["allowConsentClick"] == input.allow_consent_click,
                "重试须沿用原岗位、设备、资料和授权"
            );
        }
        for old in entries {
            let overlaps = old["jobIds"]
                .as_array()
                .context("投递记录缺少岗位")?
                .iter()
                .filter_map(Value::as_str)
                .any(|id| {
                    input.job_ids.iter().any(|s| s == id)
                        || self
                            .catalog
                            .get(id)
                            .is_some_and(|j| urls.contains(&j["applicationUrl"]))
                });
            if overlaps {
                ensure!(input.retry_of.is_some(), "该岗位已有投递记录，禁止重复投递");
                let batch = self.batch(old)?;
                ensure!(
                    batch["jobs"].as_array().is_some_and(|a| a
                        .iter()
                        .any(|j| j["jobId"] == input.job_ids[0] && retryable(&batch, j))),
                    "仅允许重试明确的提交前登录失败"
                );
            }
        }
        self.gateway.call("ready", json!({"id":input.device_id}))?;
        for j in &mut selected {
            j.as_object_mut().unwrap().remove("capability");
        }
        let package = serde_json::to_vec(
            &json!({"schemaVersion":"candidate-info-package.v1","packageId":input.version_id,"candidate":version["profile"]}),
        )?;
        let file = self
            .store
            .file(&format!("{}.json", input.version_id), &package)?;
        let mut record = json!({"id":key,"mode":input.mode,"jobIds":input.job_ids,"versionId":input.version_id,
            "deviceId":input.device_id,"createdAt":now(),"runIds":[],"state":"creating","payload":input});
        // 在网关获得任务之前先独占岗位。断电恢复时只查询批次，不重发创建请求。
        list.as_array_mut().unwrap().push(record.clone());
        self.store.write("attempts", &list)?;
        let result=self.gateway.call("create",json!({
            "deviceId":input.device_id,"idempotencyKey":key,
            "request":{"schemaVersion":"auto-apply-batch-request.v1",
                "candidate":{"packageRef":file,"packageVersion":input.version_id,"packageSha256":sha(&package),
                "applicationProfile":{"schemaVersion":"candidate-application-profile.v1","revision":sha(b"[]"),"facts":[]}},
                "assets":version["assets"],"jobs":selected,
                "confirmation":{"scope":"batch","confirmedByUser":true,"confirmedAt":now(),"displayedJobIds":input.job_ids,"allowAutomaticFinalSubmit":input.mode=="auto"},
                "safety":{"allowConsentClick":input.allow_consent_click}
            }
        })).and_then(|v|v["batchId"].as_str().map(str::to_owned).context("批次回执不明确"));
        match &result {
            Ok(id) => {
                record["batchId"] = json!(id);
                record["state"] = json!("created");
            }
            Err(_) => record["state"] = json!("uncertain"),
        }
        *list.as_array_mut().unwrap().last_mut().unwrap() = record.clone();
        self.store.write("attempts", &list)?;
        result?;
        Ok(record)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn login_retry_requires_pre_submit_evidence() {
        let b = json!({"tenantId":"local","status":"completed"});
        let mut j = json!({"status":"failed","reasonCode":"login_required"});
        assert!(!retryable(&b, &j));
        j["localSubmitAuthorizedAt"] = Value::Null;
        assert!(retryable(&b, &j));
        j["receiptCommandId"] = json!("receipt");
        assert!(!retryable(&b, &j));
    }
    #[test]
    fn automatic_submission_needs_independent_consent() {
        let mut input:Input=serde_json::from_value(json!({"mode":"auto","deviceId":"test","versionId":crate::store::uuid(),"jobIds":["id"],"confirmedByUser":true,"idempotencyKey":crate::store::uuid()})).unwrap();
        assert!(input.validate(false).is_ok());
        assert!(input.validate(true).is_err());
        input.allow_automatic_final_submit = true;
        assert!(input.validate(true).is_ok());
        assert!(!input.allow_consent_click);
    }
}
