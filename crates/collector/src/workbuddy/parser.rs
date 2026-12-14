// Portions derived from cc-switch (https://github.com/farion1231/cc-switch),
// Copyright (c) 2025 Jason Young, MIT License. See THIRD_PARTY_NOTICES.md.

use serde_json::Value;

use crate::codebuddy::parser::{assistant_message, Request};
use crate::codebuddy::shared::{model_id, sdk_tokens, text};

pub(super) fn request<'a>(
    record: &'a Value,
    _native_session: &str,
    session_id: &str,
) -> Option<Request<'a>> {
    let data = &record["providerData"];
    if record["role"] == "user" || (!data["rawUsage"].is_object() && !assistant_message(record)) {
        return None;
    }
    Some(Request {
        key: format!("{session_id}:{}", text(&record["id"])?),
        model: model_id(&data["model"])
            .or_else(|| model_id(&data["requestModelId"]))
            .unwrap_or("unknown"),
        tokens: sdk_tokens(data)?,
    })
}
