//! 小浣熊积分额度查询。
//!
//! `GET https://xiaohuanxiong.com/api/web/points/v1/balance` 返回扁平的钱包分类余额
//! （每日/每月/奖励/充值/企业加油包）。这里把非零分类映射为 SwitchDock 的积分包，
//! 总可用积分取 `total_chargeable_points`（缺失时退回 `available_points`）。

use sdk::{json, Result, Value};
use switchdock_plugin_sdk as sdk;

use crate::auth;

pub fn query(params: &Value) -> Result<Value> {
    let files = params["files"].as_array().cloned().unwrap_or_default();
    let now = sdk::now();
    let session = auth::snapshot_from_files(&files, now)?;

    let data = auth::api_checked(
        "GET",
        "/api/web/points/v1/balance",
        &session.access_token,
        session.org(),
        None,
        15_000,
    )?;

    let total = auth::number_of(&data, &["total_chargeable_points", "available_points"])
        .filter(|v| *v >= 0.0);
    let available = auth::number_of(&data, &["available_points"]).filter(|v| *v >= 0.0);
    let left = total.or(available).unwrap_or(0.0);

    let wallets = [
        ("daily_points", "每日积分"),
        ("monthly_points", "每月积分"),
        ("reward_points", "奖励积分"),
        ("topup_points", "充值积分"),
        ("enterprise_topup_points", "企业加油包积分"),
    ];
    let mut packs: Vec<Value> = Vec::new();
    for (key, label) in wallets {
        let balance = auth::number_of(&data, &[key]).unwrap_or(0.0);
        if balance > 0.0 {
            packs.push(json!({
                "id": format!("wallet:{key}"),
                "name": label,
                "isDaily": false,
                "total": balance,
                "left": balance,
                "used": 0,
                "grantReason": "当前钱包余额",
            }));
        }
    }
    if packs.is_empty() && left > 0.0 {
        packs.push(json!({
            "id": "wallet:available",
            "name": "可用积分",
            "isDaily": false,
            "total": left,
            "left": left,
            "used": 0,
            "grantReason": "当前钱包余额",
        }));
    }

    let owner = data["owner_type"].as_str().unwrap_or("");
    let plan_name = match owner {
        "enterprises" => "企业账号",
        "users" => "个人账号",
        _ => "小浣熊账号",
    };
    let org_name = session.office_org_name.trim();
    let plan_name = if owner == "enterprises" && !org_name.is_empty() {
        org_name.to_string()
    } else {
        plan_name.to_string()
    };

    Ok(json!({
        "fetchedAt": now,
        "kind": "points",
        "unlimited": false,
        "planName": plan_name,
        "planLabel": "积分",
        "status": "正常",
        "total": left,
        "left": left,
        "packs": packs,
        "uid": session.user_id,
    }))
}