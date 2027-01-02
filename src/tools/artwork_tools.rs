//! operator_artwork dispatcher — port of TS `tools/artworkTools.ts`.
//!
//! LOCAL_IMAGE=true runs the local backend under one activation snapshot
//! (the active images generation resolved once per call); false runs the
//! MediaWiki backend with no snapshot (PRTS is the source of truth, not a
//! local generation that can swap mid-call).

use serde_json::Value;
use tokio::sync::Semaphore;

use super::output::{ImageBlock, ToolOutcome};
use super::zodish::{validation_error, Args};
use super::{AppHandle, DispatchFuture, DispatchResult};
use crate::domain::artwork::local::{get_artwork_local, list_artworks_local, ArtworkOutcome};
use crate::domain::artwork::mediawiki;

fn invalid_args(tool: &str, joined: String) -> DispatchResult {
    DispatchResult::Outcome(ToolOutcome::error_text(validation_error(tool, &joined)))
}

fn outcome_to_dispatch(outcome: ArtworkOutcome) -> DispatchResult {
    match outcome {
        ArtworkOutcome::Cancelled(error) => DispatchResult::RpcError(-32603, error),
        ArtworkOutcome::Message(message) => DispatchResult::Outcome(ToolOutcome::text(message)),
        ArtworkOutcome::Structured {
            data,
            markdown,
            summary,
        } => {
            let mut tool = ToolOutcome::structured(markdown, data);
            tool.summary_override = summary;
            DispatchResult::Outcome(tool)
        }
        ArtworkOutcome::Image {
            data,
            markdown,
            summary,
            image_b64,
            mime,
        } => DispatchResult::Outcome(ToolOutcome::image_result(
            markdown,
            Some(data),
            Some(summary),
            ImageBlock {
                data: image_b64,
                mime,
            },
        )),
    }
}

pub fn operator_artwork<'a>(app: &'a AppHandle, arguments: &'a Value) -> DispatchFuture<'a> {
    let mut args = Args::new(arguments);
    let operator_name = args.required_string("operator_name");
    let action = args.required_enum("action", &["list", "get"]);
    let artwork_id = args.string("artwork_id");
    let variant = args.optional_enum("variant", &["original", "large", "preview"]);
    let invalid = args.finish().err();
    Box::pin(async move {
        if invalid.is_some() {
            return invalid_args("operator_artwork", invalid.unwrap_or_default());
        }
        let (Some(operator_name), Some(action)) = (operator_name, action) else {
            unreachable!("required fields reported by finish()")
        };
        let config = app.config();

        // Get without a token is rejected before any backend work.
        if action == "get" && artwork_id.is_none() {
            return DispatchResult::Outcome(ToolOutcome::text(
                "action=get 时必须提供 artwork_id。请先用 action=list 获取。",
            ));
        }

        if config.local_image {
            static LOCAL_IMAGES: Semaphore = Semaphore::const_new(2);
            let app = app.clone();
            return super::blocking_dispatch(&LOCAL_IMAGES, move || {
                let view = match super::snapshot_for_tool(&app) {
                    Ok(view) => view,
                    Err(error) => return DispatchResult::RpcError(-32603, error),
                };
                let outcome = if action == "list" {
                    list_artworks_local(&view, &operator_name, app.config())
                } else {
                    get_artwork_local(
                        &view,
                        &operator_name,
                        artwork_id.as_deref().unwrap_or_default(),
                        variant.as_deref(),
                        app.config(),
                    )
                };
                outcome_to_dispatch(outcome)
            })
            .await;
        }

        let outcome = if action == "list" {
            mediawiki::list_artworks_mediawiki(app.wiki_transport(), &operator_name).await
        } else {
            let artwork_id = artwork_id.unwrap_or_default();
            mediawiki::get_artwork_mediawiki(
                app.wiki_transport(),
                &operator_name,
                &artwork_id,
                variant.as_deref(),
                config.prts_image_cache,
            )
            .await
        };
        outcome_to_dispatch(outcome)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tools::OutputChannel;
    use serde_json::json;
    use std::fs;

    #[tokio::test]
    async fn local_list_and_get_preserve_all_output_channels() {
        let root = std::env::temp_dir().join(format!("prts-artwork-{}", uuid::Uuid::new_v4()));
        let generation = root.join("active");
        fs::create_dir_all(&generation).unwrap();
        fs::write(
            root.join(".images_meta.json"),
            r#"{"generation_root":"active"}"#,
        )
        .unwrap();
        let name = "阿米娅(近卫)";
        let id = "char_1001_amiya2#1";
        let png = b"\x89PNG\r\n\x1a\n";
        let index = json!({
            "schemaVersion": "akdp-images/v1",
            "artworks": { (id): { "preview": {
                "file": "tiny.png", "w": 1, "h": 1, "bytes": png.len(),
                "sha256": crate::storage::digest::hash_bytes(png)
            }}}
        });
        fs::write(generation.join("index.json"), index.to_string()).unwrap();
        fs::write(generation.join("tiny.png"), png).unwrap();
        let mut config = crate::config::RuntimeConfig::from_lookup(|key| match key {
            "LOCAL_IMAGE" | "IMAGES_ENABLED" => Some("true".into()),
            "GAMEDATA_PATH" => Some(root.to_string_lossy().into_owned()),
            _ => None,
        });
        config.images_path = root.clone();
        let app = AppHandle::from_config(&config);
        let view = app.snapshot();
        for (args, expected) in [
            (
                json!({"operator_name":name, "action":"list"}),
                list_artworks_local(&view, name, &config),
            ),
            (
                json!({"operator_name":name, "action":"get", "artwork_id":id, "variant":"preview"}),
                get_artwork_local(&view, name, id, Some("preview"), &config),
            ),
        ] {
            let DispatchResult::Outcome(actual) = operator_artwork(&app, &args).await else {
                panic!("local artwork worker failed");
            };
            assert!(actual.structured.is_some());
            if args["action"] == "get" {
                assert_eq!(actual.image.as_ref().unwrap().data, "iVBORw0KGgo=");
            }
            let DispatchResult::Outcome(expected) = outcome_to_dispatch(expected) else {
                panic!("expected tool outcome");
            };
            for channel in [
                OutputChannel::Content,
                OutputChannel::Structured,
                OutputChannel::Both,
            ] {
                assert_eq!(actual.render(channel), expected.render(channel));
            }
        }
        fs::remove_dir_all(root).unwrap();
    }
}
