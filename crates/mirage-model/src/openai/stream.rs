//! The streamed form of a response: server-sent events, the last of which carries the whole response.

use serde_json::Value;

use super::response::failure;
use crate::error::Error;
use crate::stream::SseFrame;

/// Reads a stream's events down to the response they end with. The API sends the complete response (every
/// output item, the usage, the status) in its last event, `response.completed`, `response.incomplete` or
/// `response.failed`, so the deltas before it aren't needed; each finished item is kept all the same, for an
/// endpoint whose last event leaves `output` empty.
#[derive(Debug, Default)]
pub struct Accumulator {
    /// Each `response.output_item.done` item in the order it arrived, with the `output_index` it
    /// named and its place in the output: that index, or for an item that named none, the place
    /// of the item before it, which it follows.
    items: Vec<(Option<u64>, u64, Value)>,
    response: Option<Value>,
}

impl Accumulator {
    pub fn new() -> Self {
        Self::default()
    }

    /// Applies one event. An `error` event becomes the API error it describes.
    pub fn push(&mut self, frame: &SseFrame) -> Result<(), Error> {
        // What Chat Completions ends a stream with; some compatible endpoints send it here too.
        if frame.data.trim() == "[DONE]" {
            return Ok(());
        }
        let event: Value = serde_json::from_str(&frame.data).map_err(|e| Error::Stream(format!("bad event data ({e}): {}", frame.data.chars().take(200).collect::<String>())))?;
        match event["type"].as_str().or(frame.event.as_deref()).unwrap_or_default() {
            "response.output_item.done" => {
                // An item replaces the one that named its index before it. One that names no index
                // replaces nothing and is replaced by nothing: it comes after the item before it.
                let (index, item) = (event["output_index"].as_u64(), event["item"].clone());
                match self.items.iter_mut().find(|(named, _, _)| index.is_some() && *named == index) {
                    Some(known) => known.2 = item,
                    None => {
                        let place = index.or(self.items.last().map(|(_, place, _)| *place)).unwrap_or(0);
                        self.items.push((index, place, item));
                    }
                }
            }
            "response.completed" | "response.incomplete" | "response.failed" => self.response = Some(event["response"].clone()),
            // The error is the event itself, or an object inside it.
            "error" => return Err(failure(if event["error"].is_object() { &event["error"] } else { &event })),
            _ => {}
        }
        Ok(())
    }

    /// The response object. Fails if the stream ended before the response did, so a partial answer never passes
    /// as whole.
    pub fn finish(self) -> Result<Value, Error> {
        let mut response = self.response.ok_or_else(|| Error::Stream("the stream ended before the response did".into()))?;
        let empty = response["output"].as_array().is_none_or(Vec::is_empty);
        if empty
            && !self.items.is_empty()
            && let Some(response) = response.as_object_mut()
        {
            // A stable sort: items at one place stay in the order they arrived.
            let mut items = self.items;
            items.sort_by_key(|(_, place, _)| *place);
            response.insert("output".into(), items.into_iter().map(|(_, _, item)| item).collect());
        }
        Ok(response)
    }
}
