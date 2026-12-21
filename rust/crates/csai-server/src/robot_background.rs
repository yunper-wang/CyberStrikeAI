use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use base64::Engine;
use chrono::{SecondsFormat, Utc};
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use sqlx::Row;
use tokio_tungstenite::connect_async;
use tokio_tungstenite::tungstenite::Message as WebSocketMessage;
use uuid::Uuid;

use crate::db::sqlite_time_now;
use crate::robot::{config_enabled, config_text, robot_config, robot_reply};
use crate::server::AppState;

const TELEGRAM_MAX_CHARS: usize = 4096;
const SLACK_MAX_CHARS: usize = 3900;
const DISCORD_MAX_CHARS: usize = 2000;
const WECHAT_MAX_CHARS: usize = 4000;
const QQ_MAX_CHARS: usize = 3500;
const LARK_MAX_CHARS: usize = 4000;

pub fn start_background_tasks(state: &AppState) {
    let state_for_launch = state.clone();
    tokio::spawn(async move {
        launch_platform_tasks(state_for_launch).await;
    });
    let state_for_alerts = state.clone();
    tokio::spawn(async move {
        run_proactive_alert_worker(state_for_alerts).await;
    });
}

async fn launch_platform_tasks(state: AppState) {
    let telegram = robot_config(&state, "telegram");
    if config_enabled(&telegram) && !config_text(&telegram, "bot_token").trim().is_empty() {
        let task_state = state.clone();
        tokio::spawn(async move { run_telegram_loop(task_state).await });
    }
    let wechat = robot_config(&state, "wechat");
    if config_enabled(&wechat) && !config_text(&wechat, "bot_token").trim().is_empty() {
        let task_state = state.clone();
        tokio::spawn(async move { run_wechat_loop(task_state).await });
    }
    let slack = robot_config(&state, "slack");
    if config_enabled(&slack)
        && !config_text(&slack, "bot_token").trim().is_empty()
        && !config_text(&slack, "app_token").trim().is_empty()
    {
        let task_state = state.clone();
        tokio::spawn(async move { run_slack_loop(task_state).await });
    }
    let discord = robot_config(&state, "discord");
    if config_enabled(&discord) && !config_text(&discord, "bot_token").trim().is_empty() {
        let task_state = state.clone();
        tokio::spawn(async move { run_discord_loop(task_state).await });
    }
    let dingtalk = robot_config(&state, "dingtalk");
    if config_enabled(&dingtalk)
        && !config_text(&dingtalk, "client_id").trim().is_empty()
        && !config_text(&dingtalk, "client_secret").trim().is_empty()
    {
        let task_state = state.clone();
        tokio::spawn(async move { run_dingtalk_stream(task_state).await });
    }
    let lark = robot_config(&state, "lark");
    if config_enabled(&lark)
        && !config_text(&lark, "app_id").trim().is_empty()
        && !config_text(&lark, "app_secret").trim().is_empty()
    {
        let task_state = state.clone();
        std::thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build();
            match runtime {
                Ok(runtime) => runtime.block_on(run_lark_loop(task_state)),
                Err(error) => eprintln!("Lark runtime initialization failed: {error}"),
            }
        });
    }
    let qq = robot_config(&state, "qq");
    if config_enabled(&qq)
        && !config_text(&qq, "app_id").trim().is_empty()
        && !config_text(&qq, "client_secret").trim().is_empty()
    {
        let task_state = state.clone();
        tokio::spawn(async move { run_qq_loop(task_state).await });
    }
}

fn config_bool(value: &Value, key: &str) -> bool {
    value.get(key).and_then(Value::as_bool).unwrap_or(false)
}

fn config_u64(value: &Value, key: &str) -> u64 {
    value
        .get(key)
        .and_then(|value| {
            value
                .as_u64()
                .or_else(|| {
                    value
                        .as_i64()
                        .filter(|value| *value >= 0)
                        .map(|value| value as u64)
                })
                .or_else(|| value.as_str().and_then(|value| value.trim().parse().ok()))
        })
        .unwrap_or_default()
}

fn platform_base_url(config: &Value, default: &str) -> String {
    let configured = config_text(config, "api_base");
    if configured.trim().is_empty() {
        default.to_owned()
    } else {
        configured.trim().trim_end_matches('/').to_owned()
    }
}

fn identity_user_part(identity: &str) -> String {
    let identity = identity.trim();
    for marker in ["|u:", "|o:", "|n:", "|c:"] {
        if let Some(index) = identity.rfind(marker) {
            return identity[index + marker.len()..].trim().to_owned();
        }
    }
    identity
        .strip_prefix("u:")
        .unwrap_or(identity)
        .trim()
        .to_owned()
}

fn split_text_chunks(text: &str, max_chars: usize) -> Vec<String> {
    let max_chars = max_chars.max(1);
    let mut chunks = Vec::new();
    let mut current = String::new();
    for character in text.trim().chars() {
        if current.chars().count() >= max_chars {
            chunks.push(std::mem::take(&mut current));
        }
        current.push(character);
    }
    if !current.is_empty() {
        chunks.push(current);
    }
    chunks
}

async fn run_telegram_loop(state: AppState) {
    let config = robot_config(&state, "telegram");
    let token = config_text(&config, "bot_token").trim().to_owned();
    let base = platform_base_url(&config, "https://api.telegram.org");
    let allow_group = config_bool(&config, "allow_group_messages");
    let mut bot_username = config_text(&config, "bot_username").trim().to_owned();
    let client = match reqwest::Client::builder()
        .timeout(Duration::from_secs(45))
        .build()
    {
        Ok(client) => client,
        Err(error) => {
            eprintln!("Telegram client initialization failed: {error}");
            return;
        }
    };
    if bot_username.is_empty()
        && let Ok(response) = client
            .get(format!("{base}/bot{token}/getMe"))
            .send()
            .await
            .and_then(|response| response.error_for_status())
        && let Ok(value) = response.json::<Value>().await
    {
        bot_username = value
            .pointer("/result/username")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
    }
    let mut offset = config_u64(&config, "update_offset") as i64;
    let mut backoff = Duration::from_secs(5);
    loop {
        if state.lifecycle.restart_requested() {
            return;
        }
        let url = format!(
            "{base}/bot{token}/getUpdates?timeout=25&allowed_updates=%5B%22message%22%5D&offset={offset}"
        );
        let response = match client.get(&url).send().await {
            Ok(response) => response,
            Err(error) => {
                eprintln!("Telegram getUpdates failed: {error}");
                if !wait_reconnect(&state, &mut backoff).await {
                    return;
                }
                continue;
            }
        };
        let value = match response.json::<Value>().await {
            Ok(value) => value,
            Err(error) => {
                eprintln!("Telegram getUpdates response was invalid: {error}");
                if !wait_reconnect(&state, &mut backoff).await {
                    return;
                }
                continue;
            }
        };
        if value.get("ok").and_then(Value::as_bool) != Some(true) {
            eprintln!(
                "Telegram getUpdates returned an error: {}",
                value
                    .get("description")
                    .and_then(Value::as_str)
                    .unwrap_or("unknown error")
            );
            if !wait_reconnect(&state, &mut backoff).await {
                return;
            }
            continue;
        }
        backoff = Duration::from_secs(5);
        for update in value
            .get("result")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let update_id = update
                .get("update_id")
                .and_then(Value::as_i64)
                .unwrap_or_default();
            if update_id >= offset {
                offset = update_id + 1;
            }
            let Some(message) = update.get("message") else {
                continue;
            };
            if message
                .pointer("/from/is_bot")
                .and_then(Value::as_bool)
                .unwrap_or(false)
            {
                continue;
            }
            let Some(text) = message.get("text").and_then(Value::as_str) else {
                continue;
            };
            let text = text.trim();
            if text.is_empty() {
                continue;
            }
            let chat_id = message.pointer("/chat/id").and_then(Value::as_i64);
            let from_id = message.pointer("/from/id").and_then(Value::as_i64);
            let chat_type = message
                .pointer("/chat/type")
                .and_then(Value::as_str)
                .unwrap_or("private");
            let (Some(chat_id), Some(from_id)) = (chat_id, from_id) else {
                continue;
            };
            if chat_type != "private" {
                if !allow_group {
                    continue;
                }
                if !bot_username.is_empty()
                    && !text.to_ascii_lowercase().contains(&format!(
                        "@{}",
                        bot_username.trim_start_matches('@').to_ascii_lowercase()
                    ))
                {
                    continue;
                }
            }
            let external_id = if chat_type == "private" {
                format!("u:{from_id}")
            } else {
                format!("g:{chat_id}|u:{from_id}")
            };
            match robot_reply(&state, "telegram", &external_id, text).await {
                Ok(reply) => {
                    if let Err(error) = telegram_send(&client, &base, &token, chat_id, &reply).await
                    {
                        eprintln!("Telegram reply failed: {error}");
                    }
                }
                Err(error) => eprintln!("Telegram message handling failed: {error}"),
            }
        }
    }
}

async fn wait_reconnect(state: &AppState, backoff: &mut Duration) -> bool {
    let delay = *backoff;
    let mut restart = state.lifecycle.subscribe_restart();
    tokio::select! {
        _ = tokio::time::sleep(delay) => {
            *backoff = (*backoff * 2).min(Duration::from_secs(60));
            true
        }
        _ = async {
            while !*restart.borrow() {
                if restart.changed().await.is_err() {
                    break;
                }
            }
        } => false,
    }
}

async fn telegram_send(
    client: &reqwest::Client,
    base: &str,
    token: &str,
    chat_id: i64,
    text: &str,
) -> Result<(), String> {
    for chunk in split_text_chunks(text, TELEGRAM_MAX_CHARS) {
        let response = client
            .post(format!("{base}/bot{token}/sendMessage"))
            .json(&json!({"chat_id": chat_id, "text": chunk}))
            .send()
            .await
            .map_err(|error| error.to_string())?;
        if !response.status().is_success() {
            return Err(format!("sendMessage returned {}", response.status()));
        }
    }
    Ok(())
}

async fn run_wechat_loop(state: AppState) {
    let config = robot_config(&state, "wechat");
    let token = config_text(&config, "bot_token").trim().to_owned();
    let base = platform_base_url(&config, "https://ilinkai.weixin.qq.com");
    let bot_agent = {
        let configured = config_text(&config, "bot_agent");
        if configured.trim().is_empty() {
            "CyberStrikeAI/1.0".to_owned()
        } else {
            configured
        }
    };
    let client = match reqwest::Client::builder()
        .timeout(Duration::from_secs(45))
        .build()
    {
        Ok(client) => client,
        Err(error) => {
            eprintln!("WeChat iLink client initialization failed: {error}");
            return;
        }
    };
    let mut cursor = config_text(&config, "get_updates_buf");
    let mut backoff = Duration::from_secs(5);
    loop {
        if state.lifecycle.restart_requested() {
            return;
        }
        let uin = base64::engine::general_purpose::STANDARD.encode(Uuid::new_v4().as_bytes());
        let request = client
            .post(format!("{base}/ilink/bot/getupdates"))
            .header("iLink-App-Id", "bot")
            .header("AuthorizationType", "ilink_bot_token")
            .header("X-WECHAT-UIN", uin)
            .header("Authorization", format!("Bearer {token}"))
            .json(&json!({
                "get_updates_buf": cursor,
                "base_info": {"channel_version": "1.0.0", "bot_agent": bot_agent}
            }))
            .send()
            .await;
        let response = match request {
            Ok(response) => response,
            Err(error) => {
                eprintln!("WeChat iLink getupdates failed: {error}");
                if !wait_reconnect(&state, &mut backoff).await {
                    return;
                }
                continue;
            }
        };
        if !response.status().is_success() {
            eprintln!("WeChat iLink getupdates returned {}", response.status());
            if !wait_reconnect(&state, &mut backoff).await {
                return;
            }
            continue;
        }
        let value = match response.json::<Value>().await {
            Ok(value) => value,
            Err(error) => {
                eprintln!("WeChat iLink getupdates response was invalid: {error}");
                if !wait_reconnect(&state, &mut backoff).await {
                    return;
                }
                continue;
            }
        };
        if let Some(next) = value.get("get_updates_buf").and_then(Value::as_str)
            && !next.is_empty()
        {
            cursor = next.to_owned();
        }
        let messages = value
            .get("msgs")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        backoff = Duration::from_secs(5);
        for message in messages {
            if message.get("message_type").and_then(Value::as_i64) != Some(1) {
                continue;
            }
            let from_user = message
                .get("from_user_id")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .trim()
                .to_owned();
            let context_token = message
                .get("context_token")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
            let text = message
                .get("item_list")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .find(|item| item.get("type").and_then(Value::as_i64) == Some(1))
                .and_then(|item| item.pointer("/text_item/text"))
                .and_then(Value::as_str)
                .unwrap_or_default()
                .trim();
            if from_user.is_empty() || text.is_empty() {
                continue;
            }
            match robot_reply(&state, "wechat", &from_user, text).await {
                Ok(reply) => {
                    if let Err(error) = wechat_send(
                        &client,
                        &base,
                        &token,
                        &bot_agent,
                        &from_user,
                        &context_token,
                        &reply,
                    )
                    .await
                    {
                        eprintln!("WeChat iLink reply failed: {error}");
                    }
                }
                Err(error) => eprintln!("WeChat message handling failed: {error}"),
            }
        }
    }
}

async fn wechat_send(
    client: &reqwest::Client,
    base: &str,
    token: &str,
    bot_agent: &str,
    to_user: &str,
    context_token: &str,
    text: &str,
) -> Result<(), String> {
    for chunk in split_text_chunks(text, WECHAT_MAX_CHARS) {
        let uin = base64::engine::general_purpose::STANDARD.encode(Uuid::new_v4().as_bytes());
        let response = client
            .post(format!("{base}/ilink/bot/sendmessage"))
            .header("iLink-App-Id", "bot")
            .header("AuthorizationType", "ilink_bot_token")
            .header("X-WECHAT-UIN", uin)
            .header("Authorization", format!("Bearer {token}"))
            .json(&json!({
                "msg": {
                    "to_user_id": to_user,
                    "client_id": Uuid::new_v4().simple().to_string(),
                    "message_type": 2,
                    "message_state": 2,
                    "context_token": context_token,
                    "item_list": [{"type": 1, "text_item": {"text": chunk}}]
                },
                "base_info": {"channel_version": "1.0.0", "bot_agent": bot_agent}
            }))
            .send()
            .await
            .map_err(|error| error.to_string())?;
        if !response.status().is_success() {
            return Err(format!("sendmessage returned {}", response.status()));
        }
    }
    Ok(())
}

async fn run_slack_loop(state: AppState) {
    let config = robot_config(&state, "slack");
    let bot_token = config_text(&config, "bot_token").trim().to_owned();
    let app_token = config_text(&config, "app_token").trim().to_owned();
    let base = platform_base_url(&config, "https://slack.com");
    let client = match reqwest::Client::builder()
        .timeout(Duration::from_secs(60))
        .build()
    {
        Ok(client) => client,
        Err(error) => {
            eprintln!("Slack client initialization failed: {error}");
            return;
        }
    };
    let mut backoff = Duration::from_secs(5);
    loop {
        if state.lifecycle.restart_requested() {
            return;
        }
        let response = client
            .post(format!("{base}/api/apps.connections.open"))
            .bearer_auth(&app_token)
            .send()
            .await;
        let value = match response {
            Ok(response) => response.json::<Value>().await,
            Err(error) => Err(error),
        };
        let websocket_url = match value {
            Ok(value) if value.get("ok").and_then(Value::as_bool) == Some(true) => {
                value.get("url").and_then(Value::as_str).map(str::to_owned)
            }
            Ok(value) => {
                eprintln!(
                    "Slack apps.connections.open failed: {}",
                    value
                        .get("error")
                        .and_then(Value::as_str)
                        .unwrap_or("unknown")
                );
                None
            }
            Err(error) => {
                eprintln!("Slack apps.connections.open failed: {error}");
                None
            }
        };
        let Some(websocket_url) = websocket_url else {
            if !wait_reconnect(&state, &mut backoff).await {
                return;
            }
            continue;
        };
        if let Err(error) =
            run_slack_socket(state.clone(), &client, &base, &bot_token, &websocket_url).await
        {
            eprintln!("Slack Socket Mode disconnected: {error}");
        }
        if !wait_reconnect(&state, &mut backoff).await {
            return;
        }
        backoff = Duration::from_secs(5);
    }
}

async fn run_slack_socket(
    state: AppState,
    client: &reqwest::Client,
    base: &str,
    bot_token: &str,
    websocket_url: &str,
) -> Result<(), String> {
    let (stream, _) = connect_async(websocket_url)
        .await
        .map_err(|error| error.to_string())?;
    let (mut write, mut read) = stream.split();
    while let Some(message) = read.next().await {
        let message = message.map_err(|error| error.to_string())?;
        let WebSocketMessage::Text(text) = message else {
            continue;
        };
        let envelope: Value =
            serde_json::from_str(text.as_ref()).map_err(|error| error.to_string())?;
        if let Some(envelope_id) = envelope.get("envelope_id").and_then(Value::as_str) {
            write
                .send(WebSocketMessage::text(
                    json!({"envelope_id": envelope_id}).to_string(),
                ))
                .await
                .map_err(|error| error.to_string())?;
        }
        if envelope.get("type").and_then(Value::as_str) != Some("events_api") {
            continue;
        }
        let Some(payload) = envelope.get("payload") else {
            continue;
        };
        let Some(event) = payload.get("event") else {
            continue;
        };
        if event.get("bot_id").and_then(Value::as_str).is_some()
            || event.get("subtype").and_then(Value::as_str).is_some()
        {
            continue;
        }
        let event_type = event
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or_default();
        if !matches!(event_type, "message" | "app_mention") {
            continue;
        }
        if event_type == "message"
            && event.get("channel_type").and_then(Value::as_str) != Some("im")
        {
            continue;
        }
        let text = event
            .get("text")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim();
        let channel = event
            .get("channel")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let user = event
            .get("user")
            .and_then(Value::as_str)
            .unwrap_or_default();
        if text.is_empty() || channel.is_empty() || user.is_empty() {
            continue;
        }
        let team = payload
            .get("team_id")
            .and_then(Value::as_str)
            .unwrap_or("default");
        let external_id = format!("t:{team}|u:{user}");
        let task_state = state.clone();
        let task_client = client.clone();
        let task_base = base.to_owned();
        let task_token = bot_token.to_owned();
        let task_channel = channel.to_owned();
        let task_text = text.to_owned();
        tokio::spawn(async move {
            match robot_reply(&task_state, "slack", &external_id, &task_text).await {
                Ok(reply) => {
                    if let Err(error) =
                        slack_send(&task_client, &task_base, &task_token, &task_channel, &reply)
                            .await
                    {
                        eprintln!("Slack reply failed: {error}");
                    }
                }
                Err(error) => eprintln!("Slack message handling failed: {error}"),
            }
        });
    }
    Ok(())
}

async fn slack_send(
    client: &reqwest::Client,
    base: &str,
    bot_token: &str,
    channel: &str,
    text: &str,
) -> Result<(), String> {
    for chunk in split_text_chunks(text, SLACK_MAX_CHARS) {
        let response = client
            .post(format!("{base}/api/chat.postMessage"))
            .bearer_auth(bot_token)
            .json(&json!({"channel": channel, "text": chunk}))
            .send()
            .await
            .map_err(|error| error.to_string())?;
        let value = response
            .json::<Value>()
            .await
            .map_err(|error| error.to_string())?;
        if value.get("ok").and_then(Value::as_bool) != Some(true) {
            return Err(format!(
                "chat.postMessage failed: {}",
                value
                    .get("error")
                    .and_then(Value::as_str)
                    .unwrap_or("unknown")
            ));
        }
    }
    Ok(())
}

async fn run_discord_loop(state: AppState) {
    let mut backoff = Duration::from_secs(5);
    loop {
        if state.lifecycle.restart_requested() {
            return;
        }
        if let Err(error) = run_discord_session(state.clone()).await {
            eprintln!("Discord Gateway disconnected: {error}");
        }
        if !wait_reconnect(&state, &mut backoff).await {
            return;
        }
        backoff = Duration::from_secs(5);
    }
}

async fn run_discord_session(state: AppState) -> Result<(), String> {
    let config = robot_config(&state, "discord");
    let token = config_text(&config, "bot_token").trim().to_owned();
    let base = platform_base_url(&config, "https://discord.com/api/v10");
    let allow_guild = config_bool(&config, "allow_guild_messages");
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(30))
        .build()
        .map_err(|error| error.to_string())?;
    let gateway = client
        .get(format!("{base}/gateway/bot"))
        .header("Authorization", format!("Bot {token}"))
        .send()
        .await
        .map_err(|error| error.to_string())?
        .json::<Value>()
        .await
        .map_err(|error| error.to_string())?;
    let gateway_url = gateway
        .get("url")
        .and_then(Value::as_str)
        .ok_or_else(|| "Discord gateway URL is missing".to_owned())?;
    let (mut websocket, _) = connect_async(gateway_url)
        .await
        .map_err(|error| error.to_string())?;
    let hello = next_websocket_json(&mut websocket).await?;
    let heartbeat_ms = hello
        .pointer("/d/heartbeat_interval")
        .and_then(Value::as_u64)
        .unwrap_or(41_250)
        .max(1000);
    websocket
        .send(WebSocketMessage::text(
            json!({
                "op": 2,
                "d": {
                    "token": token,
                    "intents": (1 << 0) | (1 << 9) | (1 << 12) | (1 << 15),
                    "properties": {"os": "linux", "browser": "cyberstrikeai", "device": "cyberstrikeai"}
                }
            })
            .to_string(),
        ))
        .await
        .map_err(|error| error.to_string())?;
    let mut heartbeat = tokio::time::interval(Duration::from_millis(heartbeat_ms));
    heartbeat.tick().await;
    let mut sequence: Option<i64> = None;
    let mut bot_user_id = String::new();
    loop {
        tokio::select! {
            _ = heartbeat.tick() => {
                websocket.send(WebSocketMessage::text(json!({"op": 1, "d": sequence}).to_string()))
                    .await
                    .map_err(|error| error.to_string())?;
            }
            message = websocket.next() => {
                let Some(message) = message else {
                    return Err("Discord websocket closed".into());
                };
                let WebSocketMessage::Text(text) = message.map_err(|error| error.to_string())? else {
                    continue;
                };
                let frame: Value = serde_json::from_str(text.as_ref()).map_err(|error| error.to_string())?;
                if let Some(value) = frame.get("s").and_then(Value::as_i64) {
                    sequence = Some(value);
                }
                match frame.get("op").and_then(Value::as_u64) {
                    Some(1) => {
                        websocket.send(WebSocketMessage::text(json!({"op": 1, "d": sequence}).to_string()))
                            .await
                            .map_err(|error| error.to_string())?;
                    }
                    Some(7) | Some(9) => return Err("Discord requested reconnect".into()),
                    Some(0) => {
                        let event_name = frame.get("t").and_then(Value::as_str).unwrap_or_default();
                        if event_name == "READY" {
                            bot_user_id = frame.pointer("/d/user/id").and_then(Value::as_str).unwrap_or_default().to_owned();
                        } else if event_name == "MESSAGE_CREATE"
                            && let Some(data) = frame.get("d")
                        {
                                if data.pointer("/author/bot").and_then(Value::as_bool).unwrap_or(false) {
                                    continue;
                                }
                                let guild_id = data.get("guild_id").and_then(Value::as_str).unwrap_or_default();
                                if !guild_id.is_empty() && !allow_guild {
                                    continue;
                                }
                                let content = data.get("content").and_then(Value::as_str).unwrap_or_default().trim();
                                if content.is_empty() {
                                    continue;
                                }
                                if !guild_id.is_empty() && !bot_user_id.is_empty()
                                    && !content.contains(&format!("<@{bot_user_id}>"))
                                    && !content.contains(&format!("<@!{bot_user_id}>"))
                                {
                                    continue;
                                }
                                let author_id = data.pointer("/author/id").and_then(Value::as_str).unwrap_or_default();
                                let channel_id = data.get("channel_id").and_then(Value::as_str).unwrap_or_default();
                                if author_id.is_empty() || channel_id.is_empty() {
                                    continue;
                                }
                                let external_id = if guild_id.is_empty() {
                                    format!("u:{author_id}")
                                } else {
                                    format!("g:{guild_id}|u:{author_id}")
                                };
                                let task_state = state.clone();
                                let task_client = client.clone();
                                let task_base = base.clone();
                                let task_token = token.clone();
                                let task_channel = channel_id.to_owned();
                                let task_text = content.to_owned();
                                tokio::spawn(async move {
                                    match robot_reply(&task_state, "discord", &external_id, &task_text).await {
                                        Ok(reply) => {
                                            if let Err(error) = discord_send_channel(
                                                &task_client,
                                                &task_base,
                                                &task_token,
                                                &task_channel,
                                                &reply,
                                            ).await {
                                                eprintln!("Discord reply failed: {error}");
                                            }
                                        }
                                        Err(error) => eprintln!("Discord message handling failed: {error}"),
                                    }
                                });
                            }
                    }
                    _ => {}
                }
            }
        }
    }
}

fn discord_authorization(token: &str) -> String {
    if token.starts_with("Bot ") {
        token.to_owned()
    } else {
        format!("Bot {token}")
    }
}

async fn discord_send_channel(
    client: &reqwest::Client,
    base: &str,
    token: &str,
    channel_id: &str,
    text: &str,
) -> Result<(), String> {
    for chunk in split_text_chunks(text, DISCORD_MAX_CHARS) {
        let response = client
            .post(format!("{base}/channels/{channel_id}/messages"))
            .header("Authorization", discord_authorization(token))
            .json(&json!({"content": chunk}))
            .send()
            .await
            .map_err(|error| error.to_string())?;
        if !response.status().is_success() {
            return Err(format!(
                "Discord message API returned {}",
                response.status()
            ));
        }
    }
    Ok(())
}

async fn next_websocket_json(
    websocket: &mut tokio_tungstenite::WebSocketStream<
        tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
    >,
) -> Result<Value, String> {
    while let Some(message) = websocket.next().await {
        let message = message.map_err(|error| error.to_string())?;
        if let WebSocketMessage::Text(text) = message {
            return serde_json::from_str(text.as_ref()).map_err(|error| error.to_string());
        }
    }
    Err("websocket closed before a JSON frame arrived".into())
}

struct DingTalkRobotHandler {
    state: AppState,
    topic: dingtalk_stream::frames::down_message::MessageTopic,
}

#[async_trait]
impl dingtalk_stream::handlers::CallbackHandler for DingTalkRobotHandler {
    async fn process(
        &self,
        client: Arc<dingtalk_stream::DingTalkStream>,
        message: &dingtalk_stream::frames::down_message::callback_message::CallbackMessage,
        _cb_webhook_msg_sender: Option<
            tokio::sync::mpsc::Sender<
                dingtalk_stream::frames::up_message::callback_message::WebhookMessage,
            >,
        >,
    ) -> Result<dingtalk_stream::handlers::Resp, dingtalk_stream::handlers::Error> {
        let Some(data) = &message.data else {
            return Ok(dingtalk_stream::handlers::Resp::Text("ok".into()));
        };
        let Some(dingtalk_stream::frames::down_message::callback_message::MessagePayload::Text {
            text,
        }) = &data.payload
        else {
            return Ok(dingtalk_stream::handlers::Resp::Text("ok".into()));
        };
        let external_id = data.sender.sender_id.trim();
        if external_id.is_empty() || text.content.trim().is_empty() {
            return Ok(dingtalk_stream::handlers::Resp::Text("ok".into()));
        }
        let reply = match robot_reply(&self.state, "dingtalk", external_id, &text.content).await {
            Ok(reply) => reply,
            Err(error) => {
                eprintln!("DingTalk message handling failed: {error}");
                return Ok(dingtalk_stream::handlers::Resp::Text("ok".into()));
            }
        };
        for chunk in split_text_chunks(&reply, 4000) {
            client
                .send_message(
                    dingtalk_stream::frames::up_message::robot_message::RobotMessage::from(
                        dingtalk_stream::frames::up_message::robot_message::RobotPrivateMessage {
                            user_ids: vec![dingtalk_stream::frames::DingTalkUserId(
                                external_id.to_owned(),
                            )],
                            content: chunk.into(),
                        },
                    ),
                )
                .await
                .map_err(|error| dingtalk_stream::handlers::Error {
                    msg: error.to_string(),
                    code: dingtalk_stream::handlers::ErrorCode::InternalServerError,
                })?;
        }
        Ok(dingtalk_stream::handlers::Resp::Text("ok".into()))
    }

    fn topic(&self) -> &dingtalk_stream::frames::down_message::MessageTopic {
        &self.topic
    }
}

async fn run_dingtalk_stream(state: AppState) {
    use dingtalk_stream::frames::down_message::MessageTopic;
    let config = robot_config(&state, "dingtalk");
    let client_id = config_text(&config, "client_id").trim().to_owned();
    let client_secret = config_text(&config, "client_secret").trim().to_owned();
    let credential = dingtalk_stream::Credential::new(client_id, client_secret);
    let handler = Arc::new(DingTalkRobotHandler {
        state,
        topic: MessageTopic::Callback(dingtalk_stream::TOPIC_ROBOT.to_owned()),
    });
    let client = Arc::new(
        dingtalk_stream::DingTalkStream::new(credential)
            .register_callback_handler(handler)
            .await,
    );
    match Arc::clone(&client).start().await {
        Ok((_client, join)) => {
            if let Err(error) = join.await {
                eprintln!("DingTalk Stream task failed: {error}");
            }
        }
        Err(error) => eprintln!("DingTalk Stream startup failed: {error}"),
    }
}

async fn run_lark_loop(state: AppState) {
    loop {
        if state.lifecycle.restart_requested() {
            return;
        }
        let result = run_lark_session(state.clone()).await;
        if state.lifecycle.restart_requested() {
            return;
        }
        if let Err(error) = result {
            eprintln!("Lark long connection failed: {error}");
        }
        tokio::time::sleep(Duration::from_secs(5)).await;
    }
}

async fn run_lark_session(state: AppState) -> Result<(), String> {
    use open_lark::client::ws_client::LarkWsClient;
    use open_lark::prelude::{AppType, EventDispatcherHandler, LarkClient};
    use open_lark::service::im::v1::p2_im_message_receive_v1::P2ImMessageReceiveV1;
    let config = robot_config(&state, "lark");
    let app_id = config_text(&config, "app_id").trim().to_owned();
    let app_secret = config_text(&config, "app_secret").trim().to_owned();
    let client = Arc::new(
        LarkClient::builder(&app_id, &app_secret)
            .with_app_type(AppType::SelfBuild)
            .with_enable_token_cache(true)
            .build(),
    );
    let client_config = Arc::new(client.config.clone());
    let callback_state = state.clone();
    let callback_client = client.clone();
    let handler = EventDispatcherHandler::builder()
        .register_p2_im_message_receive_v1(move |event: P2ImMessageReceiveV1| {
            let task_state = callback_state.clone();
            let task_client = callback_client.clone();
            tokio::spawn(async move {
                let data = event.event;
                if data.message.message_type != "text" {
                    return;
                }
                let content: Value = match serde_json::from_str(&data.message.content) {
                    Ok(value) => value,
                    Err(_) => return,
                };
                let text = content
                    .get("text")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .trim();
                let open_id = data.sender.sender_id.open_id.trim();
                if text.is_empty() || open_id.is_empty() {
                    return;
                }
                let reply = match robot_reply(&task_state, "lark", open_id, text).await {
                    Ok(reply) => reply,
                    Err(error) => {
                        eprintln!("Lark message handling failed: {error}");
                        return;
                    }
                };
                for chunk in split_text_chunks(&reply, LARK_MAX_CHARS) {
                    if let Err(error) =
                        lark_sdk_send(&task_client, &data.message.chat_id, &chunk).await
                    {
                        eprintln!("Lark reply failed: {error}");
                        break;
                    }
                }
            });
        })
        .map_err(|error| error.to_string())?
        .build();
    LarkWsClient::open(client_config, handler)
        .await
        .map_err(|error| format!("{error:?}"))
}

async fn lark_sdk_send(
    client: &open_lark::prelude::LarkClient,
    receive_id: &str,
    text: &str,
) -> Result<(), String> {
    use open_lark::prelude::{CreateMessageRequest, CreateMessageRequestBody};
    let content =
        serde_json::to_string(&json!({"text": text})).map_err(|error| error.to_string())?;
    let request = CreateMessageRequest::builder()
        .receive_id_type("chat_id")
        .request_body(
            CreateMessageRequestBody::builder()
                .receive_id(receive_id)
                .msg_type("text")
                .content(content)
                .build(),
        )
        .build();
    client
        .im
        .v1
        .message
        .create(request, None)
        .await
        .map_err(|error| error.to_string())?;
    Ok(())
}

async fn run_qq_loop(state: AppState) {
    let mut backoff = Duration::from_secs(5);
    loop {
        if state.lifecycle.restart_requested() {
            return;
        }
        if let Err(error) = run_qq_session(state.clone()).await {
            eprintln!("QQ gateway disconnected: {error}");
            if !wait_reconnect(&state, &mut backoff).await {
                return;
            }
            backoff = Duration::from_secs(5);
        }
    }
}

async fn run_qq_session(state: AppState) -> Result<(), String> {
    use qqbot_sdk_rs::{
        Bot, BotMode, C2cMessageReceive, ClientConfig, GatewayClient, GatewayConfig,
        GroupAtMessageCreate, Intents,
    };
    let config = robot_config(&state, "qq");
    let app_id = config_text(&config, "app_id").trim().to_owned();
    let secret = config_text(&config, "client_secret").trim().to_owned();
    let sandbox = config_bool(&config, "sandbox");
    let mut sdk_config = ClientConfig {
        mode: BotMode::PublicWebSocket,
        ..Default::default()
    };
    if sandbox {
        sdk_config.api_base_url = "https://sandbox.api.sgroup.qq.com".into();
    }
    let bot =
        Arc::new(Bot::with_config(app_id, secret, sdk_config).map_err(|error| error.to_string())?);
    {
        let task_state = state.clone();
        bot.on("C2C_MESSAGE_CREATE", move |event| {
            let task_state = task_state.clone();
            async move {
                let data = event.parse::<C2cMessageReceive>()?;
                let text = data.content.as_deref().unwrap_or_default().trim();
                let user_id = data
                    .user_openid
                    .as_deref()
                    .or_else(|| {
                        data.author
                            .as_ref()
                            .and_then(|user| user.user_openid.as_deref())
                    })
                    .or_else(|| data.author.as_ref().and_then(|user| user.id.as_deref()))
                    .unwrap_or_default()
                    .trim();
                if text.is_empty() || user_id.is_empty() {
                    return Ok(());
                }
                let external_id = format!("u:{user_id}");
                let reply = match robot_reply(&task_state, "qq", &external_id, text).await {
                    Ok(reply) => reply,
                    Err(error) => {
                        eprintln!("QQ message handling failed: {error}");
                        return Ok(());
                    }
                };
                for chunk in split_text_chunks(&reply, QQ_MAX_CHARS) {
                    data.reply(qqbot_sdk_rs::segment::text(chunk)).await?;
                }
                Ok(())
            }
        })
        .await;
    }
    {
        let task_state = state.clone();
        bot.on("GROUP_AT_MESSAGE_CREATE", move |event| {
            let task_state = task_state.clone();
            async move {
                let data = event.parse::<GroupAtMessageCreate>()?;
                let text = data.content.as_deref().unwrap_or_default().trim();
                let user_id = data
                    .author
                    .as_ref()
                    .and_then(|user| user.user_openid.as_deref().or(user.id.as_deref()))
                    .unwrap_or_default()
                    .trim();
                let group_id = data.group_openid.as_deref().unwrap_or_default().trim();
                if text.is_empty() || user_id.is_empty() || group_id.is_empty() {
                    return Ok(());
                }
                let external_id = format!("g:{group_id}|u:{user_id}");
                let reply = match robot_reply(&task_state, "qq", &external_id, text).await {
                    Ok(reply) => reply,
                    Err(error) => {
                        eprintln!("QQ group message handling failed: {error}");
                        return Ok(());
                    }
                };
                for chunk in split_text_chunks(&reply, QQ_MAX_CHARS) {
                    data.reply(qqbot_sdk_rs::segment::text(chunk)).await?;
                }
                Ok(())
            }
        })
        .await;
    }
    let router = bot.event_router();
    let mut gateway_config = GatewayConfig::for_bot(&bot);
    gateway_config.intents.insert(Intents::GROUP_AND_C2C_EVENT);
    GatewayClient::new(bot, router, gateway_config)
        .map_err(|error| error.to_string())?
        .run()
        .await
        .map_err(|error| error.to_string())
}

async fn run_proactive_alert_worker(state: AppState) {
    loop {
        if state.lifecycle.restart_requested() {
            return;
        }
        if let Err(error) = process_due_vulnerability_alerts(&state).await {
            eprintln!("Robot proactive alert worker failed: {error}");
        }
        let mut restart = state.lifecycle.subscribe_restart();
        tokio::select! {
            _ = tokio::time::sleep(Duration::from_secs(30)) => {}
            _ = async {
                while !*restart.borrow() {
                    if restart.changed().await.is_err() {
                        break;
                    }
                }
            } => {}
        }
    }
}

async fn process_due_vulnerability_alerts(state: &AppState) -> Result<(), String> {
    let rows = sqlx::query(
        r#"
        SELECT d.id, d.platform, d.external_user_id, d.attempts, d.next_attempt_at,
               v.id AS vulnerability_id, v.title, v.severity, v.target, v.impact,
               v.recommendation
        FROM vulnerability_alert_deliveries d
        JOIN vulnerabilities v ON v.id = d.vulnerability_id
        WHERE d.status IN ('pending', 'retry')
        ORDER BY d.next_attempt_at, d.id
        LIMIT 50
        "#,
    )
    .fetch_all(state.db.pool())
    .await
    .map_err(|error| error.to_string())?;
    for row in rows {
        let next_attempt: String = row.get("next_attempt_at");
        if !alert_delivery_is_due(&next_attempt) {
            continue;
        }
        let id: i64 = row.get("id");
        let platform: String = row.get("platform");
        let external_user_id: String = row.get("external_user_id");
        if !supports_proactive(&platform) {
            continue;
        }
        let message = format_vulnerability_alert(
            row.get::<String, _>("vulnerability_id").as_str(),
            row.get::<String, _>("title").as_str(),
            row.get::<String, _>("severity").as_str(),
            row.get::<Option<String>, _>("target").as_deref(),
            row.get::<Option<String>, _>("impact").as_deref(),
            row.get::<Option<String>, _>("recommendation").as_deref(),
        );
        let config = robot_config(state, &platform);
        let send_result = send_proactive(&config, &platform, &external_user_id, &message).await;
        let attempts: i64 = row.get("attempts");
        let now = sqlite_time_now();
        match send_result {
            Ok(()) => {
                let _ = sqlx::query(
                    "UPDATE vulnerability_alert_deliveries SET status = 'sent', attempts = attempts + 1, last_error = '', updated_at = ? WHERE id = ?",
                )
                .bind(&now)
                .bind(id)
                .execute(state.db.pool())
                .await;
            }
            Err(error) => {
                let attempts = attempts + 1;
                let status = if attempts >= 5 { "failed" } else { "retry" };
                let exponent = attempts.clamp(1, 6) as u32;
                let next_attempt = Utc::now() + chrono::Duration::minutes(1_i64 << exponent.min(6));
                let _ = sqlx::query(
                    "UPDATE vulnerability_alert_deliveries SET status = ?, attempts = ?, next_attempt_at = ?, last_error = ?, updated_at = ? WHERE id = ?",
                )
                .bind(status)
                .bind(attempts)
                .bind(next_attempt.to_rfc3339_opts(SecondsFormat::Millis, true))
                .bind(error.chars().take(1000).collect::<String>())
                .bind(&now)
                .bind(id)
                .execute(state.db.pool())
                .await;
            }
        }
    }
    Ok(())
}

fn alert_delivery_is_due(value: &str) -> bool {
    if let Ok(parsed) = chrono::DateTime::parse_from_rfc3339(value) {
        return parsed.with_timezone(&Utc) <= Utc::now();
    }
    if let Ok(parsed) = chrono::NaiveDateTime::parse_from_str(value, "%Y-%m-%d %H:%M:%S") {
        return parsed.and_utc() <= Utc::now();
    }
    true
}

fn supports_proactive(platform: &str) -> bool {
    matches!(
        platform.trim().to_ascii_lowercase().as_str(),
        "telegram" | "slack" | "discord" | "wecom" | "lark"
    )
}

fn format_vulnerability_alert(
    id: &str,
    title: &str,
    severity: &str,
    target: Option<&str>,
    impact: Option<&str>,
    recommendation: Option<&str>,
) -> String {
    let label = match severity.trim().to_ascii_lowercase().as_str() {
        "critical" => "严重",
        "high" => "高危",
        "medium" => "中危",
        "low" => "低危",
        _ => "信息",
    };
    let fallback = |value: Option<&str>| {
        let value = value.unwrap_or_default().trim();
        if value.is_empty() {
            "未填写".to_owned()
        } else if value.chars().count() > 300 {
            format!("{}…", value.chars().take(300).collect::<String>())
        } else {
            value.to_owned()
        }
    };
    format!(
        "🚨 新漏洞提醒\n\n标题：{}\n严重程度：{}（{}）\n目标：{}\n影响：{}\n修复建议：{}\n漏洞 ID：{}\n\n请核实目标版本与实际暴露情况。",
        title.trim(),
        label,
        severity.trim(),
        fallback(target),
        fallback(impact),
        fallback(recommendation),
        id.trim()
    )
}

async fn send_proactive(
    config: &Value,
    platform: &str,
    external_user_id: &str,
    message: &str,
) -> Result<(), String> {
    let platform = platform.trim().to_ascii_lowercase();
    let user_id = identity_user_part(external_user_id);
    if user_id.is_empty() {
        return Err("invalid robot recipient".into());
    }
    match platform.as_str() {
        "telegram" => {
            let token = config_text(config, "bot_token");
            let chat_id = user_id
                .parse::<i64>()
                .map_err(|_| "invalid Telegram user id".to_owned())?;
            let base = platform_base_url(config, "https://api.telegram.org");
            let client = reqwest::Client::builder()
                .timeout(Duration::from_secs(15))
                .build()
                .map_err(|error| error.to_string())?;
            telegram_send(&client, &base, token.trim(), chat_id, message).await
        }
        "slack" => {
            let token = config_text(config, "bot_token");
            let base = platform_base_url(config, "https://slack.com");
            let client = reqwest::Client::builder()
                .timeout(Duration::from_secs(15))
                .build()
                .map_err(|error| error.to_string())?;
            let open = client
                .post(format!("{base}/api/conversations.open"))
                .bearer_auth(token.trim())
                .json(&json!({"users": user_id}))
                .send()
                .await
                .map_err(|error| error.to_string())?
                .json::<Value>()
                .await
                .map_err(|error| error.to_string())?;
            let channel = open
                .pointer("/channel/id")
                .and_then(Value::as_str)
                .ok_or_else(|| {
                    format!(
                        "conversations.open failed: {}",
                        open.get("error")
                            .and_then(Value::as_str)
                            .unwrap_or("unknown")
                    )
                })?;
            slack_send(&client, &base, token.trim(), channel, message).await
        }
        "discord" => {
            let token = config_text(config, "bot_token");
            let base = platform_base_url(config, "https://discord.com/api/v10");
            let client = reqwest::Client::builder()
                .timeout(Duration::from_secs(15))
                .build()
                .map_err(|error| error.to_string())?;
            let channel = client
                .post(format!("{base}/users/@me/channels"))
                .header("Authorization", discord_authorization(token.trim()))
                .json(&json!({"recipient_id": user_id}))
                .send()
                .await
                .map_err(|error| error.to_string())?
                .json::<Value>()
                .await
                .map_err(|error| error.to_string())?;
            let channel_id = channel
                .get("id")
                .and_then(Value::as_str)
                .ok_or_else(|| "Discord DM channel creation failed".to_owned())?;
            discord_send_channel(&client, &base, token.trim(), channel_id, message).await
        }
        "wecom" => send_wecom_proactive(config, &user_id, message).await,
        "lark" => send_lark_proactive(config, external_user_id, message).await,
        other => Err(format!(
            "platform {other} does not support proactive alerts"
        )),
    }
}

async fn send_wecom_proactive(config: &Value, user_id: &str, message: &str) -> Result<(), String> {
    if !config_enabled(config) {
        return Err("wecom is not configured".into());
    }
    let corp_id = config_text(config, "corp_id");
    let secret = config_text(config, "secret");
    let agent_id = config_u64(config, "agent_id");
    if corp_id.trim().is_empty() || secret.trim().is_empty() || agent_id == 0 {
        return Err("wecom proactive API is not configured".into());
    }
    let base = platform_base_url(config, "https://qyapi.weixin.qq.com");
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(15))
        .build()
        .map_err(|error| error.to_string())?;
    let token_value = client
        .get(format!("{base}/cgi-bin/gettoken"))
        .query(&[("corpid", corp_id.trim()), ("corpsecret", secret.trim())])
        .send()
        .await
        .map_err(|error| error.to_string())?
        .json::<Value>()
        .await
        .map_err(|error| error.to_string())?;
    let token = token_value
        .get("access_token")
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| {
            format!(
                "wecom token failed: {}",
                token_value
                    .get("errmsg")
                    .and_then(Value::as_str)
                    .unwrap_or("unknown")
            )
        })?;
    for chunk in split_text_chunks(message, 2000) {
        let result = client
            .post(format!("{base}/cgi-bin/message/send"))
            .query(&[("access_token", token)])
            .json(&json!({
                "touser": user_id,
                "msgtype": "text",
                "agentid": agent_id,
                "text": {"content": chunk},
                "safe": 0
            }))
            .send()
            .await
            .map_err(|error| error.to_string())?
            .json::<Value>()
            .await
            .map_err(|error| error.to_string())?;
        if result.get("errcode").and_then(Value::as_i64).unwrap_or(1) != 0 {
            return Err(format!(
                "wecom send failed: {}",
                result
                    .get("errmsg")
                    .and_then(Value::as_str)
                    .unwrap_or("unknown")
            ));
        }
    }
    Ok(())
}

fn lark_recipient(identity: &str) -> (&'static str, String) {
    let identity = identity.trim();
    if let Some(index) = identity.rfind("|o:") {
        return ("open_id", identity[index + 3..].trim().to_owned());
    }
    if let Some(index) = identity.rfind("|n:") {
        return ("union_id", identity[index + 3..].trim().to_owned());
    }
    if let Some(index) = identity.rfind("|u:") {
        return ("user_id", identity[index + 3..].trim().to_owned());
    }
    if let Some(index) = identity.rfind("|c:") {
        return ("chat_id", identity[index + 3..].trim().to_owned());
    }
    for (prefix, kind) in [
        ("o:", "open_id"),
        ("u:", "user_id"),
        ("n:", "union_id"),
        ("c:", "chat_id"),
    ] {
        if let Some(value) = identity.strip_prefix(prefix) {
            return (kind, value.trim().to_owned());
        }
    }
    ("open_id", identity.to_owned())
}

async fn send_lark_proactive(config: &Value, identity: &str, message: &str) -> Result<(), String> {
    if !config_enabled(config) {
        return Err("lark is not configured".into());
    }
    let app_id = config_text(config, "app_id");
    let app_secret = config_text(config, "app_secret");
    if app_id.trim().is_empty() || app_secret.trim().is_empty() {
        return Err("lark is not configured".into());
    }
    let (receive_id_type, receive_id) = lark_recipient(identity);
    if receive_id.is_empty() {
        return Err("invalid lark recipient".into());
    }
    let base = platform_base_url(config, "https://open.feishu.cn");
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(15))
        .build()
        .map_err(|error| error.to_string())?;
    let token_value = client
        .post(format!(
            "{base}/open-apis/auth/v3/tenant_access_token/internal"
        ))
        .json(&json!({"app_id": app_id.trim(), "app_secret": app_secret.trim()}))
        .send()
        .await
        .map_err(|error| error.to_string())?
        .json::<Value>()
        .await
        .map_err(|error| error.to_string())?;
    let token = token_value
        .get("tenant_access_token")
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| {
            format!(
                "lark token failed: {}",
                token_value
                    .get("msg")
                    .and_then(Value::as_str)
                    .unwrap_or("unknown")
            )
        })?;
    for chunk in split_text_chunks(message, LARK_MAX_CHARS) {
        let content =
            serde_json::to_string(&json!({"text": chunk})).map_err(|error| error.to_string())?;
        let result = client
            .post(format!("{base}/open-apis/im/v1/messages"))
            .query(&[("receive_id_type", receive_id_type)])
            .bearer_auth(token)
            .json(&json!({
                "receive_id": receive_id,
                "msg_type": "text",
                "content": content
            }))
            .send()
            .await
            .map_err(|error| error.to_string())?
            .json::<Value>()
            .await
            .map_err(|error| error.to_string())?;
        if result.get("code").and_then(Value::as_i64).unwrap_or(1) != 0 {
            return Err(format!(
                "lark send failed: {}",
                result
                    .get("msg")
                    .and_then(Value::as_str)
                    .unwrap_or("unknown")
            ));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chunking_respects_unicode_character_boundaries() {
        let chunks = split_text_chunks("一二三四五", 2);
        assert_eq!(chunks, vec!["一二", "三四", "五"]);
    }

    #[test]
    fn robot_identity_parsing_covers_platform_suffixes() {
        assert_eq!(identity_user_part("g:123|u:alice"), "alice");
        assert_eq!(identity_user_part("t:team|u:U1"), "U1");
        assert_eq!(identity_user_part("u:bob"), "bob");
        assert_eq!(lark_recipient("ou_1|o:ou_1"), ("open_id", "ou_1".into()));
        assert_eq!(lark_recipient("u:u_1"), ("user_id", "u_1".into()));
        assert_eq!(
            lark_recipient("plain_open_id"),
            ("open_id", "plain_open_id".into())
        );
    }

    #[test]
    fn alert_format_falls_back_and_truncates_long_fields() {
        let long = "a".repeat(320);
        let message =
            format_vulnerability_alert("v-1", "测试漏洞", "high", Some(&long), None, Some("修复"));
        assert!(message.contains("高危（high）"));
        assert!(message.contains(&format!("{}…", "a".repeat(300))));
        assert!(message.contains("影响：未填写"));
    }

    #[test]
    fn delivery_due_parser_supports_rfc3339_and_sqlite_formats() {
        let past = (Utc::now() - chrono::Duration::minutes(5))
            .to_rfc3339_opts(SecondsFormat::Millis, true);
        let future = (Utc::now() + chrono::Duration::minutes(5))
            .to_rfc3339_opts(SecondsFormat::Millis, true);
        assert!(alert_delivery_is_due(&past));
        assert!(!alert_delivery_is_due(&future));
        assert!(alert_delivery_is_due("invalid"));
    }
}
