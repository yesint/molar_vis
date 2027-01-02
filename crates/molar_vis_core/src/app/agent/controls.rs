//! Inspect the actual widgets produced by the last egui pass. Keep this
//! separate from the durable scene API: widget IDs only describe the live UI.
use eframe::egui::{
    self,
    accesskit::{Action, ActionData, ActionRequest, Node, NodeId, Role, TreeUpdate},
};
use serde_json::{json, Value};

#[derive(Default)]
pub(super) struct Controls(Option<TreeUpdate>);

impl egui::plugin::Plugin for Controls {
    fn debug_name(&self) -> &'static str {
        "MolAR Vis agent controls"
    }
    fn setup(&mut self, ctx: &egui::Context) {
        ctx.enable_accesskit();
    }
    fn output_hook(&mut self, output: &mut egui::FullOutput) {
        self.0.clone_from(&output.platform_output.accesskit_update);
    }
}

const ACTIONS: &[(&str, Action)] = &[
    ("click", Action::Click),
    ("focus", Action::Focus),
    ("set", Action::SetValue),
    ("increment", Action::Increment),
    ("decrement", Action::Decrement),
];

// Include the label and role so reused positional IDs do not silently
// retarget an action after a menu closes or a row changes.
fn key(id: NodeId, n: &Node) -> String {
    format!(
        "{:016x}",
        egui::Id::new((id.0, n.role() as u8, n.label(), n.author_id())).value()
    )
}

impl Controls {
    pub(super) fn inspect(&self, gaps_only: bool) -> Result<Value, String> {
        let tree = self.0.as_ref().ok_or("no UI frame available")?;
        let mut items = Vec::new();
        for (id, n) in &tree.nodes {
            let Some(rect) = n.bounds() else { continue };
            let actions: Vec<_> = ACTIONS
                .iter()
                .filter_map(|(name, a)| n.supports_action(*a).then_some(*name))
                .collect();
            // Selectable text receives a click action for copying. Explicitly
            // clickable labels (including tabs) retain keyboard focus.
            if n.role() == Role::Label
                && !n.supports_action(Action::Focus)
                && n.author_id().is_none()
            {
                continue;
            }
            if actions.is_empty()
                && matches!(
                    n.role(),
                    Role::Window | Role::Pane | Role::Label | Role::Image | Role::TextRun
                )
            {
                continue;
            }
            if n.is_hidden() || rect.width() <= 0.0 || rect.height() <= 0.0 {
                continue;
            }
            let value = if let Some(v) = n.numeric_value() {
                json!(v)
            } else if let Some(open) = n.is_expanded() {
                json!(open)
            } else if let Some(selected) = n.is_selected() {
                json!(selected)
            } else if let Some(s) = n.value() {
                json!(s)
            } else if let Some(t) = n.toggled() {
                match t {
                    egui::accesskit::Toggled::True => json!(true),
                    egui::accesskit::Toggled::False => json!(false),
                    egui::accesskit::Toggled::Mixed => json!("mixed"),
                }
            } else {
                Value::Null
            };
            let mut gaps = Vec::new();
            if n.label().is_none_or(|s| {
                !s.chars()
                    .any(|c| !c.is_whitespace() && !('\u{e000}'..='\u{f8ff}').contains(&c))
            }) {
                gaps.push("label");
            }
            if n.author_id().is_none() {
                gaps.push("binding");
            }
            // The viewport and splitter use pointer gestures in logical points.
            // Numeric fields must support writing values, not just focus.
            let numeric = matches!(n.role(), Role::Slider | Role::SpinButton);
            if (numeric && !n.supports_action(Action::SetValue))
                || (actions.iter().all(|a| *a == "focus") && n.author_id() != Some("input"))
            {
                gaps.push("action");
            }
            // Momentary actions such as Zoom are checked against the scene.
            let stateful = numeric
                || matches!(
                    n.role(),
                    Role::CheckBox
                        | Role::RadioButton
                        | Role::Tab
                        | Role::TextInput
                        | Role::ComboBox
                        | Role::Splitter
                )
                || matches!(
                    n.author_id(),
                    Some(
                        "pick"
                            | "panel"
                            | "expand"
                            | "show"
                            | "view_popup"
                            | "center_pick"
                            | "material"
                            | "color"
                            | "style"
                            | "control"
                    )
                );
            if stateful && value.is_null() {
                gaps.push("value");
            }
            if gaps_only && gaps.is_empty() {
                continue;
            }
            items.push(json!({
                "id":key(*id,n),"role":format!("{:?}",n.role()),"label":n.label(),
                "enabled":!n.is_disabled(),"focused":tree.focus==*id,
                "rect":[rect.x0,rect.y0,rect.x1,rect.y1],
                "actions":actions,"value":value,"binding":n.author_id(),"gaps":gaps,
                "min":n.min_numeric_value(),"max":n.max_numeric_value()
            }));
        }
        items.sort_by_key(|item| {
            (
                item["rect"][1].as_f64().unwrap_or_default() as i32,
                item["rect"][0].as_f64().unwrap_or_default() as i32,
            )
        });
        Ok(Value::Array(items))
    }

    pub(super) fn event(
        &self,
        id: &str,
        action: &str,
        value: Option<f64>,
    ) -> Result<egui::Event, String> {
        let tree = self.0.as_ref().ok_or("no UI frame available")?;
        let (target, n) = tree
            .nodes
            .iter()
            .find(|(i, n)| key(*i, n) == id)
            .ok_or("control changed or disappeared; request controls again")?;
        if n.is_disabled() || n.is_hidden() {
            return Err("control is disabled or hidden".into());
        }
        let (_, action) = ACTIONS
            .iter()
            .find(|(name, a)| *name == action && n.supports_action(*a))
            .ok_or("action unavailable for this control")?;
        let data = match (action, value) {
            (Action::SetValue, Some(x))
                if x.is_finite()
                    && !n.min_numeric_value().is_some_and(|min| x < min)
                    && !n.max_numeric_value().is_some_and(|max| x > max) =>
            {
                Some(ActionData::NumericValue(x))
            }
            (Action::SetValue, _) => return Err("set requires a numeric value in range".into()),
            (_, Some(_)) => return Err("only set takes a value".into()),
            _ => None,
        };
        Ok(egui::Event::AccessKitActionRequest(ActionRequest {
            action: *action,
            target_tree: tree.tree_id,
            target_node: *target,
            data,
        }))
    }
}
