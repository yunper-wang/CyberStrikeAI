use std::path::{Path, PathBuf};
use std::time::Duration;

use agent_core::{ContentPart, Message, ModelSpec, Role};
use agent_provider::{ModelProvider, ModelRequest, ModelStreamEvent, RoutingProvider};
use base64::Engine;
use image::ImageFormat;
use image::imageops::FilterType;
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

use crate::config::{AiChannelConfig, AppConfig, VisionConfig};
use crate::server::{ApiError, AppState};

const ALLOWED_IMAGE_EXTENSIONS: &[&str] =
    &["png", "jpg", "jpeg", "webp", "gif", "bmp", "tif", "tiff"];

pub struct ImagePayload {
    pub bytes: Vec<u8>,
    pub mime_type: String,
}

pub struct PreprocessMeta {
    pub original_bytes: u64,
    pub original_width: u32,
    pub original_height: u32,
    pub output_width: u32,
    pub output_height: u32,
    pub output_bytes: usize,
    pub output_mime_type: String,
    pub jpeg_quality: u8,
    pub mode: &'static str,
}

impl PreprocessMeta {
    fn to_json(&self) -> Value {
        json!({
            "original_bytes": self.original_bytes,
            "original_width": self.original_width,
            "original_height": self.original_height,
            "output_width": self.output_width,
            "output_height": self.output_height,
            "output_bytes": self.output_bytes,
            "output_mime_type": self.output_mime_type,
            "jpeg_quality": self.jpeg_quality,
            "mode": self.mode,
        })
    }
}

fn normalize_provider(raw: &str) -> String {
    match raw.trim().to_ascii_lowercase().as_str() {
        "" | "openai_compatible" | "openai" => "openai".into(),
        "claude" | "anthropic" => "anthropic".into(),
        "deepseek" => "deepseek".into(),
        other => other.to_owned(),
    }
}

fn channel_model_spec(id: &str, channel: &AiChannelConfig) -> ModelSpec {
    let mut spec = ModelSpec::new(normalize_provider(&channel.provider), channel.model.trim());
    spec.base_url =
        (!channel.base_url.trim().is_empty()).then(|| channel.base_url.trim().to_owned());
    spec.api_key = (!channel.api_key.trim().is_empty()).then(|| channel.api_key.trim().to_owned());
    spec.headers = channel.headers.clone();
    spec.context_window = channel
        .context_window
        .or(channel.max_total_tokens)
        .filter(|value| *value > 0)
        .unwrap_or(128_000);
    spec.max_tokens = channel.max_completion_tokens;
    spec.channel_id = Some(id.to_owned());
    spec.channel_name = (!channel.name.trim().is_empty()).then(|| channel.name.trim().to_owned());
    spec
}

pub fn effective_vision_model(config: &AppConfig) -> Result<ModelSpec, String> {
    let vision = &config.vision;
    if !vision.enabled {
        return Err("vision is disabled; set vision.enabled=true in configuration".into());
    }
    let default_channel = {
        let preferred = config.ai.default_channel.trim();
        if preferred.is_empty() {
            config.ai.channels.iter().next()
        } else {
            config.ai.channels.get_key_value(preferred)
        }
    };
    let mut spec = if !vision.channel_id.trim().is_empty() {
        let id = vision.channel_id.trim();
        let channel = config
            .ai
            .channels
            .get(id)
            .ok_or_else(|| format!("vision channel {id} does not exist in ai.channels"))?;
        channel_model_spec(id, channel)
    } else if let Some((id, channel)) = default_channel {
        channel_model_spec(id, channel)
    } else {
        let openai = &config.openai;
        let mut spec = ModelSpec::new(normalize_provider(&openai.provider), openai.model.trim());
        if openai.model.trim().is_empty() {
            spec.model = "gpt-4.1-mini".into();
        }
        spec.base_url =
            (!openai.base_url.trim().is_empty()).then(|| openai.base_url.trim().to_owned());
        spec.api_key =
            (!openai.api_key.trim().is_empty()).then(|| openai.api_key.trim().to_owned());
        spec.headers = openai.headers.clone();
        spec.max_tokens = openai.max_completion_tokens;
        spec
    };
    let custom_identity = !vision.provider.trim().is_empty()
        || !vision.base_url.trim().is_empty()
        || !vision.api_key.trim().is_empty();
    if custom_identity {
        spec.headers.clear();
    }
    if !vision.provider.trim().is_empty() {
        spec.provider = normalize_provider(&vision.provider);
    }
    if !vision.base_url.trim().is_empty() {
        spec.base_url = Some(vision.base_url.trim().to_owned());
    }
    if !vision.api_key.trim().is_empty() {
        spec.api_key = Some(vision.api_key.trim().to_owned());
    }
    if !vision.model.trim().is_empty() {
        spec.model = vision.model.trim().to_owned();
    }
    if spec.model.trim().is_empty() {
        return Err("vision model is not configured".into());
    }
    if spec
        .api_key
        .as_deref()
        .unwrap_or_default()
        .trim()
        .is_empty()
        && spec.provider != "echo"
    {
        return Err(
            "vision API key is empty; set vision.api_key, the selected ai channel api_key, or openai.api_key"
                .into(),
        );
    }
    spec.image_input = Some(true);
    spec.reasoning = Some(false);
    Ok(spec)
}

fn allowed_extension(path: &Path) -> bool {
    path.extension()
        .and_then(|value| value.to_str())
        .map(str::to_ascii_lowercase)
        .is_some_and(|ext| ALLOWED_IMAGE_EXTENSIONS.contains(&ext.as_str()))
}

pub fn resolve_image_path(raw: &str, cwd: &Path) -> Result<PathBuf, ApiError> {
    let raw = raw.trim();
    if raw.is_empty() {
        return Err(ApiError::BadRequest("path is empty".into()));
    }
    let candidate = {
        let path = Path::new(raw);
        if path.is_absolute() {
            path.to_path_buf()
        } else {
            cwd.join(path)
        }
    };
    let canonical = std::fs::canonicalize(&candidate).unwrap_or(candidate);
    if !allowed_extension(&canonical) {
        return Err(ApiError::BadRequest(
            "unsupported image extension; use a file with a matching image extension such as .png or .jpg"
                .into(),
        ));
    }
    let metadata = std::fs::metadata(&canonical)
        .map_err(|error| ApiError::BadRequest(format!("stat: {error}")))?;
    if !metadata.is_file() {
        return Err(ApiError::BadRequest("not a regular file".into()));
    }
    if metadata.len() > 1 << 30 {
        return Err(ApiError::BadRequest("file too large on disk".into()));
    }
    Ok(canonical)
}

fn mime_for_format(format: ImageFormat) -> Option<&'static str> {
    match format {
        ImageFormat::Png => Some("image/png"),
        ImageFormat::Jpeg => Some("image/jpeg"),
        ImageFormat::Gif => Some("image/gif"),
        ImageFormat::WebP => Some("image/webp"),
        ImageFormat::Bmp => Some("image/bmp"),
        ImageFormat::Tiff => Some("image/tiff"),
        _ => None,
    }
}

pub fn preprocess_image_file(
    path: &Path,
    config: &VisionConfig,
) -> Result<(ImagePayload, PreprocessMeta), ApiError> {
    let metadata =
        std::fs::metadata(path).map_err(|error| ApiError::BadRequest(format!("stat: {error}")))?;
    let original_bytes = metadata.len();
    let max_image_bytes = config.max_image_bytes_effective();
    if original_bytes > max_image_bytes {
        return Err(ApiError::BadRequest(format!(
            "file size {original_bytes} exceeds max_image_bytes {max_image_bytes}"
        )));
    }
    let reader = image::ImageReader::open(path)
        .map_err(|error| ApiError::BadRequest(format!("open image: {error}")))?
        .with_guessed_format()
        .map_err(|error| ApiError::BadRequest(format!("detect image format: {error}")))?;
    let format = reader
        .format()
        .ok_or_else(|| ApiError::BadRequest("unrecognized image format".into()))?;
    let (original_width, original_height) = reader
        .into_dimensions()
        .map_err(|error| ApiError::BadRequest(format!("decode image config: {error}")))?;
    let max_dim = config.max_dimension_effective();
    let max_payload = config.max_payload_bytes_effective();
    let skip_threshold = config.skip_preprocess_below_bytes_effective();
    let long_edge = original_width.max(original_height);

    if skip_threshold > 0
        && original_bytes <= skip_threshold
        && long_edge <= max_dim
        && original_bytes as usize <= max_payload
        && let Some(mime) = mime_for_format(format)
    {
        let bytes = std::fs::read(path)
            .map_err(|error| ApiError::BadRequest(format!("read image: {error}")))?;
        let meta = PreprocessMeta {
            original_bytes,
            original_width,
            original_height,
            output_width: original_width,
            output_height: original_height,
            output_bytes: bytes.len(),
            output_mime_type: mime.to_owned(),
            jpeg_quality: 0,
            mode: "passthrough",
        };
        return Ok((
            ImagePayload {
                bytes,
                mime_type: mime.to_owned(),
            },
            meta,
        ));
    }

    let decoded = image::ImageReader::open(path)
        .map_err(|error| ApiError::BadRequest(format!("open image: {error}")))?
        .with_guessed_format()
        .map_err(|error| ApiError::BadRequest(format!("detect image format: {error}")))?
        .decode()
        .map_err(|error| ApiError::BadRequest(format!("decode image: {error}")))?;
    let quality = config.jpeg_quality_effective();
    let mut dim = max_dim;
    for attempt in 0..6 {
        if attempt > 0 {
            dim = (((dim as f64) * 0.85).round() as u32).max(256);
        }
        let resized = decoded.resize(dim, dim, FilterType::Lanczos3);
        let rgb = resized.to_rgb8();
        let (out_width, out_height) = (rgb.width(), rgb.height());
        let mut q = quality;
        while q >= 60 {
            let mut cursor = std::io::Cursor::new(Vec::new());
            let mut encoder = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut cursor, q);
            encoder
                .encode_image(&rgb)
                .map_err(|error| ApiError::BadRequest(format!("encode jpeg: {error}")))?;
            let bytes = cursor.into_inner();
            if bytes.len() <= max_payload {
                let meta = PreprocessMeta {
                    original_bytes,
                    original_width,
                    original_height,
                    output_width: out_width,
                    output_height: out_height,
                    output_bytes: bytes.len(),
                    output_mime_type: "image/jpeg".into(),
                    jpeg_quality: q,
                    mode: "jpeg",
                };
                return Ok((
                    ImagePayload {
                        bytes,
                        mime_type: "image/jpeg".into(),
                    },
                    meta,
                ));
            }
            q -= 5;
        }
    }
    Err(ApiError::BadRequest(format!(
        "could not compress image under max_payload_bytes {max_payload}"
    )))
}

fn build_vision_prompt(question: &str) -> String {
    let question = question.trim();
    let question = if question.is_empty() {
        "请对图片做通用描述，侧重授权安全测试场景（可见文本、表单、按钮、验证码、错误信息、技术栈线索）。"
    } else {
        question
    };
    let looks_like_captcha = {
        let lower = question.to_ascii_lowercase();
        [
            "验证码",
            "captcha",
            "verification code",
            "verify code",
            "vcode",
            "图形码",
        ]
        .iter()
        .any(|keyword| lower.contains(keyword))
            || (question.contains("只输出")
                && (question.contains("字符") || lower.contains("character")))
    };
    let extra = if looks_like_captcha {
        "\n若为验证码：仅输出你辨认出的字符序列，不要空格、标点、解释；看不清则明确说无法识别。"
    } else {
        ""
    };
    format!(
        "你是授权安全测试助手。请根据图片回答用户问题，只描述你能从图中确认的内容，不要编造。\n用户问题：{question}{extra}"
    )
}

pub async fn analyze_image_with_model(
    model: ModelSpec,
    config: &VisionConfig,
    image: &ImagePayload,
    question: &str,
) -> Result<String, ApiError> {
    if image.bytes.is_empty() {
        return Err(ApiError::BadRequest("empty image payload".into()));
    }
    let data = base64::engine::general_purpose::STANDARD.encode(&image.bytes);
    let request = ModelRequest {
        model,
        system_prompt: String::new(),
        messages: vec![Message {
            role: Role::User,
            content: vec![
                ContentPart::Text {
                    text: build_vision_prompt(question),
                },
                ContentPart::Image {
                    mime_type: image.mime_type.clone(),
                    data,
                },
            ],
            tool_calls: Vec::new(),
            tool_call_id: None,
            name: None,
            is_error: None,
        }],
        tools: Vec::new(),
    };
    let timeout = Duration::from_secs(config.timeout_seconds_effective());
    let provider = RoutingProvider::new();
    let cancellation = CancellationToken::new();
    tokio::time::timeout(timeout, async {
        let mut stream = provider
            .stream(request, cancellation)
            .await
            .map_err(|error| ApiError::BadGateway(format!("vision model call failed: {error}")))?;
        let mut output = String::new();
        while let Some(event) = futures_util::StreamExt::next(&mut stream).await {
            match event {
                Ok(ModelStreamEvent::TextDelta(delta)) => output.push_str(&delta),
                Ok(ModelStreamEvent::ThinkingDelta(_))
                | Ok(ModelStreamEvent::ThinkingSignatureDelta(_))
                | Ok(ModelStreamEvent::ToolCallDelta(_))
                | Ok(ModelStreamEvent::Usage(_))
                | Ok(ModelStreamEvent::Finished { .. }) => {}
                Err(error) => {
                    return Err(ApiError::BadGateway(format!(
                        "vision model stream failed: {error}"
                    )));
                }
            }
        }
        if output.trim().is_empty() {
            return Err(ApiError::BadGateway(
                "vision model returned an empty response".into(),
            ));
        }
        Ok(output.trim().to_owned())
    })
    .await
    .map_err(|_| ApiError::BadGateway("vision model call timed out".into()))?
}

pub(crate) async fn execute_tool(
    state: &AppState,
    session: crate::auth::Session,
    arguments: &Value,
) -> Result<Value, ApiError> {
    if !session.has_permission("agent:execute") {
        return Err(ApiError::Forbidden(
            "missing permission: agent:execute".into(),
        ));
    }
    let path_raw = arguments
        .get("path")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| ApiError::BadRequest("path is required".into()))?;
    let question = arguments
        .get("question")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let cwd =
        std::env::current_dir().map_err(|error| ApiError::Internal(format!("getwd: {error}")))?;
    let path = resolve_image_path(path_raw, &cwd)?;
    let (image, meta) = preprocess_image_file(&path, &state.config.vision)?;
    let model = effective_vision_model(&state.config).map_err(ApiError::BadRequest)?;
    let summary = analyze_image_with_model(model, &state.config.vision, &image, question).await?;
    Ok(json!({
        "path": path.to_string_lossy(),
        "preprocess": meta.to_json(),
        "summary": summary,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_unsupported_image_extension() {
        let directory = tempfile::tempdir().unwrap();
        let file = directory.path().join("note.txt");
        std::fs::write(&file, b"hello").unwrap();
        let error = resolve_image_path(file.to_str().unwrap(), directory.path()).unwrap_err();
        assert!(error.to_string().contains("unsupported image extension"));
    }

    #[test]
    fn resolves_relative_path_and_passthrough_small_image() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("small.png");
        let image = image::RgbImage::from_pixel(8, 8, image::Rgb([10, 20, 30]));
        image.save(&path).unwrap();
        let resolved = resolve_image_path("small.png", directory.path()).unwrap();
        assert_eq!(resolved, std::fs::canonicalize(&path).unwrap());
        let config = VisionConfig {
            skip_preprocess_below_bytes: 1024 * 1024,
            ..VisionConfig::default()
        };
        let (payload, meta) = preprocess_image_file(&resolved, &config).unwrap();
        assert_eq!(meta.mode, "passthrough");
        assert_eq!(payload.mime_type, "image/png");
        assert_eq!(meta.output_width, 8);
    }

    #[test]
    fn compresses_large_image_into_jpeg() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("large.png");
        let image = image::RgbImage::from_fn(600, 600, |x, y| {
            image::Rgb([(x % 256) as u8, (y % 256) as u8, ((x + y) % 256) as u8])
        });
        image.save(&path).unwrap();
        let config = VisionConfig {
            max_dimension: 128,
            max_payload_bytes: 64 * 1024,
            skip_preprocess_below_bytes: 0,
            ..VisionConfig::default()
        };
        let (payload, meta) = preprocess_image_file(&path, &config).unwrap();
        assert_eq!(meta.mode, "jpeg");
        assert_eq!(payload.mime_type, "image/jpeg");
        assert!(meta.output_width <= 128 && meta.output_height <= 128);
        assert!(payload.bytes.len() <= 64 * 1024);
    }
}
