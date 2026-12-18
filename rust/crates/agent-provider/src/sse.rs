use crate::ProviderError;

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum SseItem {
    Data(String),
    Done,
}

#[derive(Default)]
pub(crate) struct SseDecoder {
    pending: Vec<u8>,
    data_lines: Vec<String>,
}

impl SseDecoder {
    pub(crate) fn push(
        &mut self,
        chunk: &[u8],
        output: &mut Vec<SseItem>,
    ) -> Result<(), ProviderError> {
        self.pending.extend_from_slice(chunk);
        while let Some(position) = self.pending.iter().position(|byte| *byte == b'\n') {
            let mut line: Vec<u8> = self.pending.drain(..=position).collect();
            line.pop();
            if line.last() == Some(&b'\r') {
                line.pop();
            }
            self.process_line(&line, output)?;
        }
        Ok(())
    }

    pub(crate) fn finish(&mut self, output: &mut Vec<SseItem>) -> Result<(), ProviderError> {
        if !self.pending.is_empty() {
            let line = std::mem::take(&mut self.pending);
            self.process_line(&line, output)?;
        }
        self.flush_event(output);
        Ok(())
    }

    fn process_line(
        &mut self,
        raw: &[u8],
        output: &mut Vec<SseItem>,
    ) -> Result<(), ProviderError> {
        let line = std::str::from_utf8(raw).map_err(|error| {
            ProviderError::Protocol(format!("invalid UTF-8 in SSE line: {error}"))
        })?;

        if line.is_empty() {
            self.flush_event(output);
            return Ok(());
        }
        if line.starts_with(':') {
            return Ok(());
        }

        if let Some(value) = line.strip_prefix("data:") {
            let value = value.strip_prefix(' ').unwrap_or(value);
            if value.trim() == "[DONE]" {
                self.data_lines.clear();
                output.push(SseItem::Done);
            } else {
                self.data_lines.push(value.to_string());
            }
        }
        Ok(())
    }

    fn flush_event(&mut self, output: &mut Vec<SseItem>) {
        if self.data_lines.is_empty() {
            return;
        }
        let payload = self.data_lines.join("\n");
        self.data_lines.clear();
        if payload.trim() == "[DONE]" {
            output.push(SseItem::Done);
        } else {
            output.push(SseItem::Data(payload));
        }
    }
}
