//! Encounter scenes and the choices that lead into them.

use std::collections::{BTreeMap, HashMap};
use std::fmt::Write;

use serde::{Deserialize, Serialize};
use serde_json::json;

use super::{
    append_heading, append_text, strip_html_tags, ModeEntryDetail, ModeNodeSummary, RoguelikeEntry,
    TopicMount,
};

#[derive(Deserialize)]
pub(super) struct Scene {
    id: String,
    title: Option<String>,
    description: Option<String>,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all(deserialize = "camelCase"))]
pub(super) struct Choice {
    id: String,
    title: Option<String>,
    description: Option<String>,
    #[serde(skip_serializing)]
    next_scene_id: Option<String>,
}

pub(super) struct SceneEntry {
    scene: Scene,
    incoming_choices: Vec<Choice>,
}

pub(super) fn mount(
    topic: &mut TopicMount<'_>,
    scenes: BTreeMap<String, Scene>,
    choices: BTreeMap<String, Choice>,
) -> Result<(), String> {
    if scenes.is_empty() {
        return Ok(());
    }
    let mut incoming: HashMap<String, Vec<Choice>> = HashMap::new();
    for mut choice in choices.into_values() {
        if let Some(id) = choice.next_scene_id.take() {
            incoming.entry(id).or_default().push(choice);
        }
    }
    let mut dir = topic.category("scene", "事件场景", Some("Encounter / Scene"))?;
    for scene in scenes.into_values() {
        let id = scene.id.clone();
        let name = title_or_id(scene.title.as_deref(), &id).to_owned();
        let description = scene.description.clone();
        let mut incoming_choices = incoming.remove(&id).unwrap_or_default();
        incoming_choices.sort_by(|a, b| a.id.cmp(&b.id));
        dir.add_entry(
            &id,
            &name,
            description.as_deref(),
            RoguelikeEntry::Scene(SceneEntry {
                scene,
                incoming_choices,
            }),
        )?;
    }
    Ok(())
}

fn title_or_id<'a>(title: Option<&'a str>, id: &'a str) -> &'a str {
    title.filter(|title| !title.trim().is_empty()).unwrap_or(id)
}

impl SceneEntry {
    pub(super) fn detail(&self, summary: &ModeNodeSummary) -> ModeEntryDetail {
        let mut body = String::new();
        append_text(&mut body, "描述", self.scene.description.as_deref());
        if !self.incoming_choices.is_empty() {
            append_heading(&mut body, "通往此场景的选项");
            for choice in &self.incoming_choices {
                let name = title_or_id(choice.title.as_deref(), &choice.id);
                let _ = write!(body, "\n- {} · `{}`", strip_html_tags(name), choice.id);
                if let Some(desc) = choice
                    .description
                    .as_deref()
                    .filter(|desc| !desc.is_empty())
                {
                    let _ = write!(body, " · {}", strip_html_tags(desc));
                }
            }
        }
        ModeEntryDetail {
            summary: summary.clone(),
            fields: json!({
                "id": self.scene.id,
                "title": self.scene.title,
                "description": self.scene.description,
                "incoming_choices": self.incoming_choices,
            }),
            body,
            links: Vec::new(),
        }
    }
}
