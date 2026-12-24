//! E6d: image parts render in their place among the texts, each as one
//! `<|vision_start|><|image_pad|><|vision_end|>` segment, and
//! `render_with_images` hands out the sources in the order they were
//! rendered. Video, audio and document parts stay errors; images in system
//! and assistant messages are errors.

use serde_json::{json, Value};

const VISION: &str = "<|vision_start|><|image_pad|><|vision_end|>";

/// The segments as (text, special) pairs: every segment of these bodies
/// borrows from the request body.
fn segs(body: &Value) -> Vec<(&str, bool)> {
    use std::borrow::Cow;
    let rendered = engine_prompt::render(body).expect("render succeeds");
    rendered
        .into_iter()
        .map(|s| match s.text {
            Cow::Borrowed(t) => (t, s.special),
            Cow::Owned(t) => panic!("a segment that does not borrow: {t}"),
        })
        .collect()
}

fn sources(body: &Value) -> Vec<String> {
    let (_segs, src) = engine_prompt::render_with_images(body).expect("render succeeds");
    src.iter().map(|s| s.to_string()).collect()
}

/// text + image + text in one user message: the image renders between the
/// two texts; the source is the image_url string as it was sent.
#[test]
fn text_image_text() {
    let body = json!({
        "messages": [{"role": "user", "content": [
            {"type": "text", "text": "hola"},
            {"type": "image_url", "image_url": "data:image/png;base64,QUJD"},
            {"type": "text", "text": "adios"}
        ]}]
    });
    assert_eq!(
        segs(&body),
        vec![
            ("<|im_start|>system\n", true),
            ("Reasoning effort is set to high.", false),
            ("<|im_end|>\n", true),
            ("<|im_start|>user\n", true),
            ("hola", false),
            (VISION, true),
            ("adios", false),
            ("<|im_end|>\n", true),
            ("<|im_start|>assistant\n", true),
            ("<think>", true),
        ]
    );
    assert_eq!(sources(&body), vec!["data:image/png;base64,QUJD"]);
}

/// Two images in two messages (a user one and a tool one), in the shapes of
/// `_image_source`: the image_url dict and the input_image. The sources come
/// out in render order.
#[test]
fn two_images_two_messages() {
    let body = json!({
        "messages": [
            {"role": "user", "content": [
                {"type": "image_url", "image_url": {"url": "data:image/png;base64,QUI="}}
            ]},
            {"role": "tool", "tool_call_id": "c1", "content": [
                {"type": "input_image", "image_url": "data:image/jpeg;base64,QQ=="}
            ]}
        ]
    });
    assert_eq!(
        segs(&body),
        vec![
            ("<|im_start|>system\n", true),
            ("Reasoning effort is set to high.", false),
            ("<|im_end|>\n", true),
            ("<|im_start|>user\n", true),
            (VISION, true),
            ("<|im_end|>\n", true),
            ("<|im_start|>tool\n", true),
            (VISION, true),
            ("\n<|im_end|>\n", true),
            ("<|im_start|>assistant\n", true),
            ("<think>", true),
        ]
    );
    assert_eq!(
        sources(&body),
        vec!["data:image/png;base64,QUI=", "data:image/jpeg;base64,QQ=="]
    );
}

/// The `image` part with a base64 source: the source becomes the data: URL;
/// the url source of an `image` part stays the path as sent.
#[test]
fn image_part_shapes() {
    let body = json!({
        "messages": [{"role": "user", "content": [
            {"type": "image", "source": {"type": "base64",
                "media_type": "image/png", "data": "QUJD"}},
            {"type": "image", "source": {"url": "/tmp/a.png"}}
        ]}]
    });
    assert_eq!(segs(&body), vec![
        ("<|im_start|>system\n", true),
        ("Reasoning effort is set to high.", false),
        ("<|im_end|>\n", true),
        ("<|im_start|>user\n", true),
        (VISION, true),
        (VISION, true),
        ("<|im_end|>\n", true),
        ("<|im_start|>assistant\n", true),
        ("<think>", true),
    ]);
    assert_eq!(
        sources(&body),
        vec!["data:image/png;base64,QUJD", "/tmp/a.png"]
    );
}

/// Tool results may be reordered: the sources follow the render order (the
/// restored call order), not the order the body sent them.
#[test]
fn sources_follow_render_order() {
    let body = json!({
        "messages": [
            {"role": "assistant", "content": "", "tool_calls": [
                {"id": "c1", "type": "function",
                 "function": {"name": "f", "arguments": "{}"}},
                {"id": "c2", "type": "function",
                 "function": {"name": "f", "arguments": "{}"}}
            ]},
            {"role": "tool", "tool_call_id": "c2", "content": [
                {"type": "image_url", "image_url": "data:image/png;base64,QUI="}
            ]},
            {"role": "tool", "tool_call_id": "c1", "content": [
                {"type": "image_url", "image_url": "data:image/png;base64,QUJD"}
            ]}
        ]
    });
    assert_eq!(
        sources(&body),
        vec!["data:image/png;base64,QUJD", "data:image/png;base64,QUI="]
    );
}

/// Images are allowed in user and tool messages only: a system or an
/// assistant message with an image part is an error.
#[test]
fn images_in_system_and_assistant_are_errors() {
    for role in ["system", "assistant"] {
        let body = json!({"messages": [{
            "role": role,
            "content": [
                {"type": "text", "text": "hi"},
                {"type": "image_url", "image_url": "data:image/png;base64,QUJD"}
            ]
        }]});
        let e = engine_prompt::render(&body).expect_err("an image part must error");
        assert_eq!(e, format!("image parts are not allowed in {role} messages"));
        let e = engine_prompt::render_with_images(&body)
            .expect_err("an image part must error here too");
        assert_eq!(e, format!("image parts are not allowed in {role} messages"));
    }
}

/// Video, audio and document parts stay errors, alone or among images.
#[test]
fn video_audio_document_stay_errors() {
    for (part, text) in [
        (json!({"type": "video_url", "video_url": "http://x/a.mp4"}), "video parts are not supported"),
        (json!({"type": "audio", "audio_url": "http://x/a.mp3"}), "audio parts are not supported"),
        (json!({"type": "document", "document": "http://x/a.pdf"}), "document parts are not supported"),
    ] {
        let alone = json!({"messages": [{"role": "user", "content": [part]}]});
        assert_eq!(
            engine_prompt::render(&alone).expect_err("must error"),
            text
        );
        // Among images too: the image renders, then the error lands.
        let mixed = json!({"messages": [{"role": "user", "content": [
            {"type": "image_url", "image_url": "data:image/png;base64,QUJD"},
            part
        ]}]});
        assert_eq!(
            engine_prompt::render(&mixed).expect_err("must error"),
            text
        );
    }
}

/// Without images nothing changes: a plain user message renders as before.
#[test]
fn no_images_render_as_before() {
    let body = json!({"messages": [
        {"role": "system", "content": "you are careful"},
        {"role": "user", "content": [
            {"type": "text", "text": "hola"},
            {"type": "input_text", "text": "mundo"}
        ]}
    ]});
    assert_eq!(
        segs(&body),
        vec![
            ("<|im_start|>system\n", true),
            ("Reasoning effort is set to high.", false),
            ("<|im_end|>\n", true),
            ("<|im_start|>system\n", true),
            ("you are careful", false),
            ("<|im_end|>\n", true),
            ("<|im_start|>user\n", true),
            ("hola", false),
            ("mundo", false),
            ("<|im_end|>\n", true),
            ("<|im_start|>assistant\n", true),
            ("<think>", true),
        ]
    );
    assert_eq!(sources(&body), Vec::<String>::new());
}