//! Project only the mechanics explicitly declared by a topic's moduleTypes.

mod mizuki;
mod sami;
mod sarkaz;
mod underflow;
mod yan;

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::{
    append_text, deserialize_null_default, CategoryMount, DataView, Item, ModeEntry,
    ModeEntryDetail, ModeNodeSummary, RoguelikeEntry, TopicMount,
};

pub(super) use yan::CopperArchive;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct ThemeModules {
    san_check: Option<mizuki::SanCheck>,
    dice: Option<mizuki::Dice>,
    chaos: Option<sami::Chaos>,
    totem_buff: Option<sami::TotemBuff>,
    vision: Option<sami::Vision>,
    fragment: Option<sarkaz::Fragments>,
    disaster: Option<sarkaz::Disasters>,
    node_upgrade: Option<sarkaz::NodeUpgrades>,
    copper: Option<yan::Copper>,
    wrath: Option<yan::Wraths>,
    sky: Option<yan::Sky>,
    weather: Option<underflow::Weathers>,
    scrap: Option<underflow::Scraps>,
    grid_zone: Option<underflow::GridZone>,
}

type Items = BTreeMap<String, Item>;

impl ThemeModules {
    pub(super) fn mount(
        self,
        topic: &mut TopicMount<'_>,
        declared: &[String],
        items: &Items,
        copper_archive: CopperArchive,
    ) -> Result<(), String> {
        let has = |kind| declared.iter().any(|module_type| module_type == kind);
        if let Some(data) = self.san_check.filter(|_| has("SANCHECK")) {
            data.mount(topic)?;
        }
        if let Some(data) = self.dice.filter(|_| has("DICE")) {
            data.mount(topic, items)?;
        }
        if let Some(data) = self.chaos.filter(|_| has("CHAOS")) {
            data.mount(topic)?;
        }
        if let Some(data) = self.totem_buff.filter(|_| has("TOTEMBUFF")) {
            data.mount(topic, items)?;
        }
        if let Some(data) = self.vision.filter(|_| has("VISION")) {
            data.mount(topic)?;
        }
        if let Some(data) = self.fragment.filter(|_| has("FRAGMENT")) {
            data.mount(topic, items)?;
        }
        if let Some(data) = self.disaster.filter(|_| has("DISASTER")) {
            data.mount(topic)?;
        }
        if let Some(data) = self.node_upgrade.filter(|_| has("NODE_UPGRADE")) {
            data.mount(topic)?;
        }
        if let Some(data) = self.copper.filter(|_| has("COPPER")) {
            data.mount(topic, items, copper_archive)?;
        }
        if let Some(data) = self.wrath.filter(|_| has("WRATH")) {
            data.mount(topic)?;
        }
        // CANDLE only provides recruit ticket and stage IDs.
        if let Some(data) = self.sky.filter(|_| has("SKY")) {
            data.mount(topic)?;
        }
        if let Some(data) = self.weather.filter(|_| has("WEATHER")) {
            data.mount(topic)?;
        }
        if let Some(data) = self.scrap.filter(|_| has("SCRAP")) {
            data.mount(topic, items)?;
        }
        if let Some(data) = self.grid_zone.filter(|_| has("GRID_ZONE")) {
            data.mount(topic, items)?;
        }
        Ok(())
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct TypeName {
    type_name: String,
}

fn item_name<'a>(item: Option<&'a Item>, id: &'a str) -> &'a str {
    item.map(|item| item.name.as_str())
        .filter(|name| !name.is_empty())
        .unwrap_or(id)
}

/// Keep typed fields in the tree and serialize only the requested entry.
struct ModuleEntry<T> {
    fields: T,
    labels: &'static [(&'static str, &'static str)],
}

impl<T: Serialize + Send + Sync> ModeEntry for ModuleEntry<T> {
    fn detail(&self, _view: &DataView, summary: &ModeNodeSummary) -> ModeEntryDetail {
        let fields = json!(self.fields);
        let mut body = String::new();
        for &(field, label) in self.labels {
            match &fields[field] {
                Value::String(text) => append_text(&mut body, label, Some(text)),
                Value::Bool(value) => {
                    append_text(&mut body, label, Some(if *value { "是" } else { "否" }));
                }
                Value::Number(value) => append_text(&mut body, label, Some(&value.to_string())),
                Value::Array(values) => {
                    let text = values
                        .iter()
                        .filter_map(Value::as_str)
                        .collect::<Vec<_>>()
                        .join(" · ");
                    append_text(&mut body, label, Some(&text));
                }
                _ => {}
            }
        }
        ModeEntryDetail {
            summary: summary.clone(),
            fields,
            body,
            links: Vec::new(),
        }
    }
}

impl CategoryMount<'_> {
    fn add_module_entry<T: Serialize + Send + Sync + 'static>(
        &mut self,
        id: &str,
        name: &str,
        context: Option<&str>,
        summary: Option<&str>,
        fields: T,
        labels: &'static [(&'static str, &'static str)],
    ) -> Result<(), String> {
        self.add_entry_with_context(
            id,
            name,
            context,
            summary,
            RoguelikeEntry::Module(Box::new(ModuleEntry { fields, labels })),
        )
    }
}
