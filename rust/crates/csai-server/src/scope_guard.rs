//! 目标与范围纪律（增强第二批）：授权范围、验收条目与预算的共享纯函数。
//!
//! 口径（fail-closed）：
//! - 授权目标条目支持 URL、域名、域名:端口、IPv4、IPv4:端口、IPv4 CIDR、
//!   `*.域名`（含子域与主域）。裸域名只授权该域名本身，不含子域；
//!   带端口/路径的条目只授权对应端口/路径前缀。
//! - 从任务文本提取 URL 与主机样 token 后逐一与授权清单比对，
//!   任一越界即拒绝并指出该目标；无可识别目标的文本不臆测拦截。
//! - 范围快照哈希 = SHA-256(授权人 + 归一化目标清单)，确认时记录；
//!   清单或授权人变更后哈希不一致，未重新确认不得启动/继续。
//! - 花费无真实计费源：只记录上限，实际花费标注未接入，不估算冒充精确。

use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct AcceptanceItem {
    pub id: String,
    pub text: String,
    pub achieved: bool,
    pub evidence_note: String,
    pub achieved_by: String,
    pub achieved_at: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct ScopeDiscipline {
    pub authorized_targets: Vec<String>,
    pub authorizer: String,
    pub authorization_confirmed: bool,
    pub authorization_confirmed_by: String,
    pub authorization_confirmed_at: String,
    /// 已确认范围的快照哈希；未确认或变更未确认时与当前哈希不一致。
    pub scope_hash: String,
    pub acceptance_items: Vec<AcceptanceItem>,
    /// 时间预算上限（分钟），0 = 未设置。
    pub time_budget_minutes: i64,
    /// 花费预算上限（分），0 = 未设置。无真实计费源，仅记录与提示。
    pub cost_budget_cents: i64,
    pub cost_currency: String,
}

impl ScopeDiscipline {
    pub fn current_scope_hash(&self) -> String {
        scope_hash(&self.authorized_targets, &self.authorizer)
    }

    /// 已确认且快照与当前清单一致才算授权有效。
    pub fn authorization_valid(&self) -> bool {
        self.authorization_confirmed
            && !self.authorized_targets.is_empty()
            && !self.authorizer.trim().is_empty()
            && !self.scope_hash.is_empty()
            && self.scope_hash == self.current_scope_hash()
    }

    pub fn missing_acceptance(&self) -> Vec<String> {
        missing_acceptance(&self.acceptance_items)
    }
}

pub fn scope_hash(targets: &[String], authorizer: &str) -> String {
    let mut material = String::from("scope-v1\n");
    material.push_str(authorizer.trim());
    material.push('\n');
    material.push_str(&targets.join("\n"));
    hex::encode(Sha256::digest(material.as_bytes()))
}

pub fn missing_acceptance(items: &[AcceptanceItem]) -> Vec<String> {
    if items.is_empty() {
        return vec!["尚未设置目标验收标准".to_owned()];
    }
    items
        .iter()
        .filter(|item| !item.achieved)
        .map(|item| item.text.clone())
        .collect()
}

/// 归一化并校验授权目标清单。任一条目非法即整体拒绝并指出条目。
pub fn normalize_targets(raw: &[String]) -> Result<Vec<String>, String> {
    let mut out: Vec<String> = Vec::new();
    for entry in raw {
        let entry = entry.trim().trim_end_matches(['，', ',', '；', ';']);
        if entry.is_empty() {
            continue;
        }
        parse_target(entry)
            .map_err(|reason| format!("授权目标「{entry}」不合法：{reason}"))?;
        let normalized = normalize_entry(entry);
        if !out.iter().any(|existing| existing == &normalized) {
            out.push(normalized);
        }
    }
    if out.len() > 500 {
        return Err("授权目标清单超过 500 条，请缩小范围".into());
    }
    Ok(out)
}

fn normalize_entry(entry: &str) -> String {
    let entry = entry.trim();
    if let Some((scheme, rest)) = entry.split_once("://") {
        let (authority, path) = match rest.find('/') {
            Some(index) => (&rest[..index], &rest[index..]),
            None => (rest, ""),
        };
        let path = if path == "/" { "" } else { path.trim_end_matches('/') };
        return format!(
            "{}://{}{}",
            scheme.to_ascii_lowercase(),
            authority.to_ascii_lowercase(),
            path
        );
    }
    entry.to_ascii_lowercase().trim_end_matches('/').to_owned()
}

#[derive(Debug, Clone, PartialEq)]
struct ParsedTarget {
    host: String,
    port: Option<u16>,
    scheme: String,
    path_prefix: String,
    wildcard: bool,
    cidr: Option<(u32, u8)>,
}

fn parse_ipv4(host: &str) -> Option<u32> {
    let parts: Vec<&str> = host.split('.').collect();
    if parts.len() != 4 {
        return None;
    }
    let mut value: u32 = 0;
    for part in parts {
        if part.is_empty() || part.len() > 3 || !part.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        let octet: u32 = part.parse().ok()?;
        if octet > 255 {
            return None;
        }
        value = (value << 8) | octet;
    }
    Some(value)
}

fn valid_host(host: &str) -> bool {
    if parse_ipv4(host).is_some() {
        return true;
    }
    if host.is_empty() || host.len() > 253 || !host.contains('.') {
        return false;
    }
    let labels: Vec<&str> = host.split('.').collect();
    let tld = labels[labels.len() - 1];
    if tld.len() < 2 || !tld.bytes().all(|b| b.is_ascii_alphabetic()) {
        return false;
    }
    labels.iter().all(|label| {
        !label.is_empty()
            && label.len() <= 63
            && label
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-')
            && !label.starts_with('-')
            && !label.ends_with('-')
    })
}

fn parse_target(entry: &str) -> Result<ParsedTarget, String> {
    let entry = entry.trim();
    if entry.is_empty() {
        return Err("为空".into());
    }
    if entry.chars().any(char::is_whitespace) {
        return Err("包含空白字符".into());
    }
    if entry == "*" || entry == "*.*" {
        return Err("不接受全通配范围".into());
    }
    // CIDR
    if let Some((addr, prefix)) = entry.split_once('/')
        && !entry.contains("://")
        && let Some(ip) = parse_ipv4(addr)
    {
        let bits: u8 = prefix
            .parse()
            .map_err(|_| "CIDR 前缀长度不合法".to_owned())?;
        if bits > 32 {
            return Err("CIDR 前缀长度不合法".into());
        }
        return Ok(ParsedTarget {
            host: addr.to_owned(),
            port: None,
            scheme: String::new(),
            path_prefix: String::new(),
            wildcard: false,
            cidr: Some((ip, bits)),
        });
    }
    let (scheme, rest) = match entry.split_once("://") {
        Some((scheme, rest)) => {
            let scheme = scheme.to_ascii_lowercase();
            if scheme != "http" && scheme != "https" {
                return Err(format!("不支持的协议 {scheme}，仅接受 http/https"));
            }
            (scheme, rest)
        }
        None => (String::new(), entry),
    };
    if rest.contains('@') {
        return Err("不接受带凭据的目标".into());
    }
    let (authority, path) = match rest.find('/') {
        Some(index) => (&rest[..index], &rest[index..]),
        None => (rest, ""),
    };
    let (host_part, port) = match authority.rsplit_once(':') {
        Some((host, port_text)) if !port_text.is_empty()
            && port_text.bytes().all(|b| b.is_ascii_digit()) =>
        {
            let port: u16 = port_text
                .parse()
                .map_err(|_| "端口不合法".to_owned())?;
            if port == 0 {
                return Err("端口不合法".into());
            }
            (host, Some(port))
        }
        _ => (authority, None),
    };
    let (wildcard, host) = match host_part.strip_prefix("*.") {
        Some(rest) => (true, rest.to_ascii_lowercase()),
        None => (false, host_part.to_ascii_lowercase()),
    };
    if host.contains('*') {
        return Err("通配只支持 *.域名 形式".into());
    }
    if !valid_host(&host) {
        return Err("不是合法的域名或 IPv4 地址".into());
    }
    if wildcard && parse_ipv4(&host).is_some() {
        return Err("IP 不支持通配".into());
    }
    Ok(ParsedTarget {
        host,
        port,
        scheme,
        path_prefix: if path == "/" {
            String::new()
        } else {
            path.trim_end_matches('/').to_owned()
        },
        wildcard,
        cidr: None,
    })
}

fn default_port(scheme: &str) -> Option<u16> {
    match scheme {
        "http" => Some(80),
        "https" => Some(443),
        _ => None,
    }
}

fn target_matches(candidate: &ParsedTarget, authorized: &ParsedTarget) -> bool {
    if let Some((network, bits)) = authorized.cidr {
        let Some(ip) = parse_ipv4(&candidate.host) else {
            return false;
        };
        let mask = if bits == 0 {
            0
        } else {
            u32::MAX << (32 - bits as u32)
        };
        return ip & mask == network & mask;
    }
    if candidate.cidr.is_some() {
        return false;
    }
    let host_ok = if authorized.wildcard {
        candidate.host == authorized.host
            || candidate
                .host
                .strip_suffix(&authorized.host)
                .is_some_and(|prefix| prefix.ends_with('.'))
    } else {
        candidate.host == authorized.host
    };
    if !host_ok {
        return false;
    }
    if !authorized.scheme.is_empty()
        && !candidate.scheme.is_empty()
        && candidate.scheme != authorized.scheme
    {
        return false;
    }
    if let Some(port) = authorized.port {
        let candidate_port = candidate.port.or_else(|| default_port(&candidate.scheme));
        if candidate_port != Some(port) {
            return false;
        }
    }
    if !authorized.path_prefix.is_empty() {
        let path = if candidate.path_prefix.is_empty() {
            "/"
        } else {
            &candidate.path_prefix
        };
        if path != authorized.path_prefix
            && !path
                .strip_prefix(&authorized.path_prefix)
                .is_some_and(|rest| rest.starts_with('/'))
        {
            return false;
        }
    }
    true
}

pub fn target_in_scope(candidate: &str, authorized: &[String]) -> bool {
    let Ok(candidate) = parse_target(candidate) else {
        return false;
    };
    authorized.iter().any(|entry| {
        parse_target(entry)
            .map(|parsed| target_matches(&candidate, &parsed))
            .unwrap_or(false)
    })
}

const FILE_EXTENSIONS: &[&str] = &[
    "txt", "md", "json", "xml", "html", "htm", "php", "jsp", "asp", "aspx", "js", "css", "png",
    "jpg", "jpeg", "gif", "svg", "pdf", "zip", "tar", "gz", "log", "csv", "yaml", "yml", "toml",
    "ini", "conf", "sql", "py", "rs", "go", "java", "sh", "exe", "dll", "doc", "docx", "xls",
    "xlsx",
];

/// 从自由文本提取 URL 与主机样 token（域名/IP，可带端口与路径）。
/// 邮箱、文件名（常见扩展名）不算目标，避免误拦。
pub fn extract_targets(text: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut push = |candidate: String| {
        let candidate = normalize_entry(&candidate);
        if parse_target(&candidate).is_ok() && !out.contains(&candidate) {
            out.push(candidate);
        }
    };
    for raw in text.split(|c: char| {
        c.is_whitespace()
            || matches!(
                c,
                '"' | '\'' | '`' | '<' | '>' | '(' | ')' | '[' | ']' | '{' | '}' | '|' | '，'
                    | '。' | '；' | '：' | '、' | '（' | '）' | '【' | '】'
            )
    }) {
        let token = raw
            .trim_matches(|c: char| matches!(c, ',' | ';' | ':' | '!' | '?' | '.' | '…' | '·'))
            .trim_end_matches(['.', ',', ';', ':', '!', '?']);
        if token.is_empty() || token.contains('@') {
            continue;
        }
        if token.contains("://") {
            push(token.to_owned());
            continue;
        }
        // 裸主机 token：host[:port][/path]，路径部分可含任意非空白。
        let authority = token.split('/').next().unwrap_or_default();
        let host = authority.rsplit_once(':').map(|(h, _)| h).unwrap_or(authority);
        let host = host.strip_prefix("*.").unwrap_or(host);
        if !valid_host(&host.to_ascii_lowercase()) {
            continue;
        }
        let tld = host.rsplit('.').next().unwrap_or_default().to_ascii_lowercase();
        if parse_ipv4(host).is_none() && FILE_EXTENSIONS.contains(&tld.as_str()) {
            continue;
        }
        push(token.to_owned());
    }
    out
}

/// 文本中越界目标清单（去重、保持出现顺序）。
pub fn out_of_scope_targets(texts: &[&str], authorized: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for text in texts {
        for candidate in extract_targets(text) {
            if !target_in_scope(&candidate, authorized) && !out.contains(&candidate) {
                out.push(candidate);
            }
        }
    }
    out
}

pub fn validate_budgets(time_budget_minutes: i64, cost_budget_cents: i64) -> Result<(), String> {
    if !(0..=60 * 24 * 30).contains(&time_budget_minutes) {
        return Err("时间预算需在 0–43200 分钟之间（0 表示未设置）".into());
    }
    if !(0..=10_000_000_000).contains(&cost_budget_cents) {
        return Err("花费预算超出可记录范围".into());
    }
    Ok(())
}

/// 解析验收条目输入：接受字符串数组或对象数组；保留既有达成状态由调用方合并。
pub fn parse_acceptance_items(raw: &Value) -> Result<Vec<AcceptanceItem>, String> {
    let Some(items) = raw.as_array() else {
        return Ok(Vec::new());
    };
    let mut out: Vec<AcceptanceItem> = Vec::new();
    for (index, item) in items.iter().enumerate() {
        let parsed = if let Some(text) = item.as_str() {
            AcceptanceItem {
                id: format!("a{}", index + 1),
                text: text.trim().to_owned(),
                ..Default::default()
            }
        } else if item.is_object() {
            let text = item
                .get("text")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .trim()
                .to_owned();
            AcceptanceItem {
                id: item
                    .get("id")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                    .map(str::to_owned)
                    .unwrap_or_else(|| format!("a{}", index + 1)),
                text,
                achieved: item
                    .get("achieved")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
                evidence_note: item
                    .get("evidenceNote")
                    .or_else(|| item.get("evidence_note"))
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .trim()
                    .to_owned(),
                achieved_by: item
                    .get("achievedBy")
                    .or_else(|| item.get("achieved_by"))
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned(),
                achieved_at: item
                    .get("achievedAt")
                    .or_else(|| item.get("achieved_at"))
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned(),
            }
        } else {
            return Err("验收条目格式不合法".into());
        };
        if parsed.text.is_empty() {
            continue;
        }
        if parsed.text.chars().count() > 500 {
            return Err("单条验收标准超过 500 字".into());
        }
        if out.iter().any(|existing: &AcceptanceItem| existing.id == parsed.id) {
            return Err(format!("验收条目 id 重复：{}", parsed.id));
        }
        out.push(parsed);
    }
    if out.len() > 100 {
        return Err("验收条目超过 100 条".into());
    }
    Ok(out)
}

/// 合并验收条目更新：新达成记录达成者/时间，取消达成清空；条目文本变更视为新条目需重新达成。
pub fn merge_acceptance_items(
    existing: &[AcceptanceItem],
    incoming: Vec<AcceptanceItem>,
    actor: &str,
    now: &str,
) -> Vec<AcceptanceItem> {
    incoming
        .into_iter()
        .map(|mut item| {
            let previous = existing.iter().find(|old| old.id == item.id);
            let same_text = previous.is_some_and(|old| old.text == item.text);
            if item.achieved && same_text {
                if let Some(old) = previous.filter(|old| old.achieved) {
                    if item.achieved_by.is_empty() {
                        item.achieved_by = old.achieved_by.clone();
                    }
                    if item.achieved_at.is_empty() {
                        item.achieved_at = old.achieved_at.clone();
                    }
                }
                if item.achieved_by.is_empty() {
                    item.achieved_by = actor.to_owned();
                }
                if item.achieved_at.is_empty() {
                    item.achieved_at = now.to_owned();
                }
            } else if item.achieved && previous.is_some() && !same_text {
                // 文本已变更：旧达成不沿用，须以新文本重新确认达成。
                item.achieved = false;
                item.achieved_by.clear();
                item.achieved_at.clear();
            } else if item.achieved {
                if item.achieved_by.is_empty() {
                    item.achieved_by = actor.to_owned();
                }
                if item.achieved_at.is_empty() {
                    item.achieved_at = now.to_owned();
                }
            } else {
                item.achieved_by.clear();
                item.achieved_at.clear();
            }
            item
        })
        .collect()
}

/// 从创建/更新请求组装纪律字段。
/// 口径：任一纪律字段出现即按完整口径校验（目标清单/授权人/验收条目必填）；
/// 全部缺省 = 存量兼容的未确认草稿（可创建、不可启动）。
#[allow(clippy::too_many_arguments)]
pub fn build_discipline(
    authorized_targets: &[String],
    authorizer: &str,
    authorization_confirmed: bool,
    acceptance_items: &Value,
    time_budget_minutes: i64,
    cost_budget_cents: i64,
    cost_currency: &str,
    existing: Option<&ScopeDiscipline>,
    actor: &str,
    now_text: &str,
) -> Result<ScopeDiscipline, String> {
    validate_budgets(time_budget_minutes, cost_budget_cents)?;
    let targets = normalize_targets(authorized_targets)?;
    let authorizer = authorizer.trim().to_owned();
    let items = parse_acceptance_items(acceptance_items)?;
    let any_field = !targets.is_empty()
        || !authorizer.is_empty()
        || authorization_confirmed
        || !items.is_empty()
        || time_budget_minutes != 0
        || cost_budget_cents != 0;
    if any_field {
        if targets.is_empty() {
            return Err("授权范围不能为空：请填写授权目标清单".into());
        }
        if authorizer.is_empty() {
            return Err("授权人不能为空".into());
        }
        if items.is_empty() {
            return Err("目标验收标准不能为空：请至少填写一条可核验条目".into());
        }
    }
    let now = now_text.to_owned();
    let items = merge_acceptance_items(
        existing.map(|d| d.acceptance_items.as_slice()).unwrap_or(&[]),
        items,
        actor,
        &now,
    );
    let mut discipline = ScopeDiscipline {
        authorized_targets: targets,
        authorizer,
        authorization_confirmed: false,
        authorization_confirmed_by: String::new(),
        authorization_confirmed_at: String::new(),
        scope_hash: String::new(),
        acceptance_items: items,
        time_budget_minutes,
        cost_budget_cents,
        cost_currency: if cost_currency.trim().is_empty() {
            "CNY".into()
        } else {
            cost_currency.trim().to_ascii_uppercase()
        },
    };
    if authorization_confirmed {
        discipline.authorization_confirmed = true;
        discipline.authorization_confirmed_by = actor.to_owned();
        discipline.authorization_confirmed_at = now;
        discipline.scope_hash = discipline.current_scope_hash();
    } else if let Some(old) = existing {
        // 未勾选确认但范围与已确认快照一致时，保留原确认记录（仅改验收/预算不需重确认）；
        // 范围或授权人已变更则确认失效，须重新勾选确认。
        if old.authorization_valid()
            && old.current_scope_hash() == discipline.current_scope_hash()
        {
            discipline.authorization_confirmed = true;
            discipline.authorization_confirmed_by = old.authorization_confirmed_by.clone();
            discipline.authorization_confirmed_at = old.authorization_confirmed_at.clone();
            discipline.scope_hash = old.scope_hash.clone();
        }
    }
    Ok(discipline)
}


#[cfg(test)]
mod tests {
    use super::*;

    fn targets(raw: &[&str]) -> Vec<String> {
        normalize_targets(&raw.iter().map(|s| s.to_string()).collect::<Vec<_>>()).unwrap()
    }

    #[test]
    fn scope_matching_rules() {
        let authorized = targets(&[
            "example.com",
            "*.internal.example.org",
            "https://app.example.net:8443/admin",
            "10.0.0.0/24",
        ]);
        assert!(target_in_scope("https://example.com/login", &authorized));
        assert!(!target_in_scope("https://sub.example.com/", &authorized));
        assert!(target_in_scope("https://a.internal.example.org/", &authorized));
        assert!(target_in_scope("https://internal.example.org/", &authorized));
        assert!(target_in_scope(
            "https://app.example.net:8443/admin/users",
            &authorized
        ));
        assert!(!target_in_scope(
            "https://app.example.net:8443/public",
            &authorized
        ));
        assert!(!target_in_scope(
            "https://app.example.net/admin",
            &authorized
        ));
        assert!(target_in_scope("10.0.0.9", &authorized));
        assert!(!target_in_scope("10.0.1.9", &authorized));
        assert!(!target_in_scope("evil-example.com", &authorized));
    }

    #[test]
    fn invalid_targets_rejected() {
        for raw in ["*", "not a host", "ftp://example.com", "https://user:pw@example.com", "example", "10.0.0.0/33"] {
            assert!(
                normalize_targets(&[raw.to_owned()]).is_err(),
                "{raw} should be rejected"
            );
        }
    }

    #[test]
    fn extract_and_out_of_scope() {
        let authorized = targets(&["example.com"]);
        let found = extract_targets(
            "检查 https://example.com/login 与 other.example.net:8080/path，联系 admin@example.com，见 report.txt",
        );
        assert_eq!(
            found,
            vec![
                "https://example.com/login".to_owned(),
                "other.example.net:8080/path".to_owned()
            ]
        );
        assert_eq!(
            out_of_scope_targets(&["访问 https://outside.example.org/x"], &authorized),
            vec!["https://outside.example.org/x".to_owned()]
        );
        assert!(out_of_scope_targets(&["无目标的通用任务"], &authorized).is_empty());
    }

    #[test]
    fn hash_changes_with_scope_or_authorizer() {
        let base = scope_hash(&targets(&["example.com"]), "张三");
        assert_ne!(base, scope_hash(&targets(&["example.com", "a.example.org"]), "张三"));
        assert_ne!(base, scope_hash(&targets(&["example.com"]), "李四"));
        assert_eq!(base, scope_hash(&targets(&["EXAMPLE.com"]), "张三"));
    }

    #[test]
    fn acceptance_merge_resets_on_text_change() {
        let existing = vec![AcceptanceItem {
            id: "a1".into(),
            text: "旧标准".into(),
            achieved: true,
            achieved_by: "甲".into(),
            achieved_at: "t0".into(),
            ..Default::default()
        }];
        let merged = merge_acceptance_items(
            &existing,
            vec![AcceptanceItem {
                id: "a1".into(),
                text: "新标准".into(),
                achieved: true,
                ..Default::default()
            }],
            "乙",
            "t1",
        );
        assert!(!merged[0].achieved);
        let merged = merge_acceptance_items(
            &existing,
            vec![AcceptanceItem {
                id: "a1".into(),
                text: "旧标准".into(),
                achieved: true,
                ..Default::default()
            }],
            "乙",
            "t1",
        );
        assert!(merged[0].achieved);
        assert_eq!(merged[0].achieved_by, "甲");
    }
}
