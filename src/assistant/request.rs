//! Both HTTP dialects and LM Studio use the same JPEG data URLs. Keep the
//! original slices borrowed until serde_json writes the final request buffer.
use super::{Turn, pi_transport::Round};
use anyhow::{Result, ensure};
use base64::{display::Base64Display, engine::general_purpose::STANDARD};
use serde::{Serialize, Serializer};
use serde_json::Value;

struct Jpeg<'a>(&'a [u8]);

impl Serialize for Jpeg<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        // serde_json streams collect_str into its writer in bounded chunks.
        serializer.collect_str(&format_args!(
            "data:image/jpeg;base64,{}",
            Base64Display::new(self.0, &STANDARD)
        ))
    }
}

#[derive(Serialize)]
struct ImageUrl<'a> {
    url: Jpeg<'a>,
    #[serde(skip_serializing_if = "Option::is_none")]
    detail: Option<&'static str>,
}

#[derive(Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Part<'a> {
    Text {
        text: &'a str,
    },
    InputText {
        text: &'a str,
    },
    ImageUrl {
        image_url: ImageUrl<'a>,
    },
    InputImage {
        image_url: Jpeg<'a>,
        #[serde(skip_serializing_if = "Option::is_none")]
        detail: Option<&'static str>,
    },
}

#[derive(Serialize)]
#[serde(untagged)]
enum Content<'a> {
    Text(&'a str),
    Parts(Vec<Part<'a>>),
}

#[derive(Serialize)]
#[serde(untagged)]
enum Message<'a> {
    Prompt {
        #[serde(skip_serializing_if = "Option::is_none")]
        r#type: Option<&'static str>,
        role: &'static str,
        content: Content<'a>,
    },
    Tool(Value),
}

#[derive(Serialize)]
#[serde(rename_all = "lowercase")]
enum Messages<'a> {
    Input(Vec<Message<'a>>),
    Messages(Vec<Message<'a>>),
}

#[derive(Serialize)]
struct Request<'a> {
    #[serde(flatten)]
    options: Value,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    tools: Vec<Value>,
    #[serde(flatten)]
    messages: Messages<'a>,
}

#[derive(Default)]
pub(super) struct Format {
    pub responses: bool,
    pub low_detail: bool,
}

pub(super) fn encode<'a>(
    options: Value,
    Format {
        responses,
        low_detail,
    }: Format,
    instructions: &str,
    history: &[Turn],
    text: &str,
    images: impl IntoIterator<Item = &'a [u8]>,
    round: Round,
) -> Result<(Vec<u8>, bool)> {
    let message = |role, content| Message::Prompt {
        r#type: responses.then_some("message"),
        role,
        content,
    };
    let mut messages = Vec::new();
    let mut capacity = 1024 + instructions.len() + text.len();
    if !responses {
        messages.push(message("system", Content::Text(instructions)));
    }
    for turn in history.iter().rev().take(3).rev() {
        messages.push(message("user", Content::Text(&turn.question)));
        messages.push(message("assistant", Content::Text(&turn.answer)));
        capacity += turn.question.len() + turn.answer.len();
    }
    let mut images = images.into_iter().peekable();
    let has_image = images.peek().is_some();
    let content = if !responses && !has_image {
        Content::Text(text)
    } else {
        let mut parts = vec![if responses {
            Part::InputText { text }
        } else {
            Part::Text { text }
        }];
        let mut remaining = 8 * 1024 * 1024;
        let detail = low_detail.then_some("low");
        for bytes in images {
            ensure!(
                !bytes.is_empty() && bytes.len() <= remaining,
                "画面为空或超过 8 MiB 总上限"
            );
            remaining -= bytes.len();
            capacity += bytes.len().div_ceil(3) * 4 + 80;
            parts.push(if responses {
                Part::InputImage {
                    image_url: Jpeg(bytes),
                    detail,
                }
            } else {
                Part::ImageUrl {
                    image_url: ImageUrl {
                        url: Jpeg(bytes),
                        detail,
                    },
                }
            });
        }
        Content::Parts(parts)
    };
    messages.push(message("user", content));
    messages.extend(round.followup.into_iter().map(Message::Tool));
    let request = Request {
        options,
        tools: round.tools,
        messages: if responses {
            Messages::Input(messages)
        } else {
            Messages::Messages(messages)
        },
    };
    let mut body = Vec::with_capacity(capacity);
    serde_json::to_writer(&mut body, &request)?;
    Ok((body, has_image))
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::Engine;
    use serde_json::json;

    #[test]
    fn multiple_chunks_padding_and_followups_use_the_native_schema() {
        let jpeg = vec![0xfb; 32 * 1024];
        let images = [&jpeg[..], &jpeg[..1]];
        for (responses, key) in [(true, "input"), (false, "messages")] {
            let followup = json!({"marker":"after images"});
            let round = Round {
                tools: vec![],
                followup: vec![followup.clone()],
            };
            let (body, has_image) = encode(
                json!({"model":"demo"}),
                Format {
                    responses,
                    low_detail: false,
                },
                "规则",
                &[],
                "问题",
                images,
                round,
            )
            .unwrap();
            assert!(has_image);
            let request: Value = serde_json::from_slice(&body).unwrap();
            assert!(request.get("tools").is_none());
            let messages = request[key].as_array().unwrap();
            assert_eq!(messages.last(), Some(&followup));
            let user = &messages[messages.len() - 2];
            assert_eq!(user.get("type").is_some(), responses);
            assert_eq!(user["content"][0]["text"], "问题");
            for (index, jpeg) in images.iter().enumerate() {
                let part = &user["content"][index + 1];
                assert!(part.get("detail").is_none() && part["image_url"].get("detail").is_none());
                let url = &part["image_url"];
                let url = if responses { url } else { &url["url"] };
                assert_eq!(
                    url,
                    &format!("data:image/jpeg;base64,{}", STANDARD.encode(jpeg))
                );
            }
        }
    }

    #[test]
    fn low_detail_is_nested_only_in_the_chat_dialect() {
        for responses in [true, false] {
            let (body, _) = encode(
                json!({}),
                Format {
                    responses,
                    low_detail: true,
                },
                "",
                &[],
                "",
                [&[1u8][..]],
                Round::default(),
            )
            .unwrap();
            let body: Value = serde_json::from_slice(&body).unwrap();
            let path = if responses {
                "/input/0/content/1/detail"
            } else {
                "/messages/1/content/1/image_url/detail"
            };
            assert_eq!(body.pointer(path).unwrap(), "low");
        }
    }

    #[test]
    fn rejects_empty_or_over_budget_images_before_encoding() {
        let jpeg = vec![0; 4 * 1024 * 1024 + 1];
        for images in [[&jpeg[..], &[][..]], [&jpeg[..], &jpeg[..]]] {
            assert!(
                encode(
                    json!({}),
                    Format::default(),
                    "",
                    &[],
                    "",
                    images,
                    Round::default()
                )
                .is_err()
            );
        }
    }
}
