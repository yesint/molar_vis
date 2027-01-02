//! Native opt-in JSON lines. The worker handles one round trip at a time, so
//! a slow reader cannot block painting or queue unbounded work on the UI thread.
#[cfg(test)]
mod audit;
mod controls;
use super::*;
use crate::{animation::ViewStep, script::Command};
use controls::Controls;
use molar::prelude::*;
use serde::Deserialize;
use serde_json::{json, Value};
use std::{
    io::{self, BufRead, Write},
    sync::{mpsc, Arc},
    time::{Duration, Instant},
};

#[derive(Deserialize, Debug)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
enum Request {
    State,
    Describe,
    Settings,
    Controls {
        #[serde(default)]
        gaps_only: bool,
    },
    Control {
        id: String,
        action: String,
        value: Option<f64>,
    },
    Params {
        mol: u64,
        rep: u64,
        updates: serde_json::Map<String, Value>,
    },
    Panel {
        visible: bool,
    },
    Expand {
        mol: u64,
        rep: Option<u64>,
        open: bool,
    },
    ViewPopup {
        on: bool,
    },
    CenterPick {
        on: bool,
    },
    Close,
    Screenshot {
        path: PathBuf,
    },
    Input {
        events: Vec<Input>,
        #[serde(default)]
        shift: bool,
        #[serde(default)]
        ctrl: bool,
        #[serde(default)]
        alt: bool,
    },
    View {
        step: ViewStep,
    },
    Projection {
        name: String,
    },
    Pick {
        mode: PickMode,
        scope: SelectionMode,
    },
    Highlight {
        mol: u64,
        text: String,
        #[serde(default)]
        combine: Combine,
    },
    ClearSelection,
    Accept {
        mol: u64,
    },
    Atoms {
        mol: u64,
        rep: Option<u64>,
        #[serde(default)]
        offset: usize,
    },
    Activate {
        mol: u64,
        rep: Option<u64>,
    },
    AddRep {
        mol: u64,
        text: String,
        style: String,
        color: String,
    },
    DeleteRep {
        mol: u64,
        rep: u64,
    },
    Select {
        mol: u64,
        rep: u64,
        text: String,
    },
    Style {
        mol: u64,
        rep: u64,
        name: String,
    },
    Color {
        mol: u64,
        rep: u64,
        name: String,
    },
    Material {
        mol: u64,
        rep: u64,
        name: String,
    },
    Show {
        mol: u64,
        rep: Option<u64>,
        visible: bool,
    },
    Member {
        group: u64,
        index: usize,
    },
    Frame {
        mol: u64,
        index: usize,
    },
    Play {
        mol: u64,
        on: bool,
    },
    Load {
        path: PathBuf,
    },
    Trajectory {
        mol: u64,
        path: PathBuf,
        #[serde(default)]
        from: usize,
        to: Option<usize>,
        stride: Option<std::num::NonZeroUsize>,
    },
    OpenSession {
        path: PathBuf,
    },
    SaveSession {
        path: PathBuf,
    },
    Undo,
    Redo,
}

#[derive(Default, Debug, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Combine {
    #[default]
    Replace,
    Add,
    Subtract,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Input {
    Move([f32; 2]),
    Down(Button),
    Up(Button),
    Wheel([f32; 2]),
    Text(String),
    Key(String),
    Release(String),
    Leave,
}
#[derive(Debug, Deserialize, Clone, Copy)]
#[serde(rename_all = "snake_case")]
enum Button {
    Left,
    Middle,
    Right,
}

impl Input {
    fn event(
        self,
        pos: &mut Option<egui::Pos2>,
        modifiers: egui::Modifiers,
    ) -> Result<egui::Event, String> {
        use egui::{Event, PointerButton};
        Ok(match self {
            Self::Move(p) => {
                *pos = Some(p.into());
                Event::PointerMoved(p.into())
            }
            Self::Leave => {
                *pos = None;
                Event::PointerGone
            }
            Self::Down(b) | Self::Up(b) => Event::PointerButton {
                pos: pos.ok_or("move the pointer before pressing a button")?,
                button: match b {
                    Button::Left => PointerButton::Primary,
                    Button::Right => PointerButton::Secondary,
                    Button::Middle => PointerButton::Middle,
                },
                pressed: matches!(self, Self::Down(_)),
                modifiers,
            },
            Self::Wheel(d) => Event::MouseWheel {
                unit: egui::MouseWheelUnit::Point,
                phase: egui::TouchPhase::Move,
                delta: d.into(),
                modifiers,
            },
            Self::Text(s) => Event::Text(s),
            Self::Key(ref name) | Self::Release(ref name) => Event::Key {
                key: egui::Key::from_name(name).ok_or_else(|| format!("unknown key {name}"))?,
                physical_key: None,
                pressed: matches!(self, Self::Key(_)),
                repeat: false,
                modifiers,
            },
        })
    }
}

enum Reply {
    Json(Value),
    Capture(PathBuf, Arc<egui::ColorImage>, f32),
}
impl Reply {
    fn encode(self) -> Result<Value, String> {
        let (path, image, scale) = match self {
            Self::Json(value) => return Ok(value),
            Self::Capture(path, image, scale) => (path, image, scale),
        };
        use image::ImageEncoder;
        let mut file = std::fs::File::create_new(&path).map_err(|e| e.to_string())?;
        image::codecs::png::PngEncoder::new(&mut file)
            .write_image(
                image.as_raw(),
                image.width() as u32,
                image.height() as u32,
                image::ExtendedColorType::Rgba8,
            )
            .map_err(|e| e.to_string())?;
        Ok(json!({"path":path,"size":image.size,"pixels_per_point":scale}))
    }
}

type Response = Result<Reply, String>;
pub(super) struct Agent {
    requests: mpsc::Receiver<Request>,
    replies: mpsc::Sender<Response>,
    capture: Option<(egui::UserData, PathBuf, Instant, f32)>,
}

impl Agent {
    pub(super) fn start(ctx: egui::Context) -> io::Result<Self> {
        ctx.add_plugin(Controls::default());
        let (tx, requests) = mpsc::channel();
        let (replies, rx) = mpsc::channel::<Response>();
        std::thread::Builder::new()
            .name("molar-vis-agent".into())
            .spawn(move || {
                for line in io::stdin().lock().lines().map_while(Result::ok) {
                    let request = serde_json::from_str::<Request>(&line);
                    let close = matches!(request, Ok(Request::Close));
                    let result = match request {
                        Ok(Request::Close) => Ok(Value::Null),
                        Err(e) => Err(e.to_string()),
                        Ok(request) => {
                            if tx.send(request).is_err() {
                                break;
                            }
                            ctx.request_repaint();
                            let Ok(reply) = rx.recv() else { break };
                            reply.and_then(Reply::encode)
                        }
                    };
                    let response = match result {
                        Ok(value) => json!({"ok":true,"result":value}),
                        Err(error) => json!({"ok":false,"error":error}),
                    };
                    let mut out = io::stdout().lock();
                    if writeln!(out, "{response}")
                        .and_then(|_| out.flush())
                        .is_err()
                    {
                        break;
                    }
                    if close {
                        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                        ctx.request_repaint();
                        break;
                    }
                }
            })?;
        Ok(Self {
            requests,
            replies,
            capture: None,
        })
    }

    pub(super) fn poll(
        &mut self,
        ctx: &egui::Context,
        input: &mut egui::RawInput,
        app: Option<&mut App>,
        error: Option<&str>,
    ) {
        if let Some((tag, path, start, scale)) = self.capture.take() {
            if let Some(image) = input.events.iter().find_map(|e| match e {
                egui::Event::Screenshot {
                    user_data, image, ..
                } if user_data == &tag => Some(image.clone()),
                _ => None,
            }) {
                let _ = self.replies.send(Ok(Reply::Capture(path, image, scale)));
            } else if start.elapsed() > Duration::from_secs(10) {
                let _ = self.replies.send(Err("screenshot timed out".into()));
            } else {
                self.capture = Some((tag, path, start, scale));
                // This hook runs before begin_pass resets delayed repaint
                // requests. Keep polling the GPU until it delivers the frame.
                ctx.request_repaint();
            }
            return;
        }
        if app.is_none() && error.is_none() {
            return;
        }
        let Ok(request) = self.requests.try_recv() else {
            return;
        };
        let Some(app) = app else {
            let _ = self.replies.send(Err(error.unwrap().to_owned()));
            return;
        };
        if let Request::Screenshot { path } = request {
            let tag = egui::UserData::new(());
            self.capture = Some((tag.clone(), path, Instant::now(), ctx.pixels_per_point()));
            ctx.send_viewport_cmd(egui::ViewportCommand::Screenshot(tag));
        } else {
            let _ = self
                .replies
                .send(app.agent_request(request, ctx, input).map(Reply::Json));
        }
        ctx.request_repaint();
    }
}

impl App {
    fn agent_state(&self, ctx: &egui::Context) -> Value {
        let molecules: Vec<_> = self.scene.molecules.iter().map(|m| {
            let reps: Vec<_> = m.reps.iter().map(|r| {
                json!({
                    "id": r.id.0, "visible": r.visible, "expanded": r.params_open, "style": r.kind, "params": r.params,
                    "color": r.color, "material": r.material.label(), "building": r.geometry_pending(),
                    "text": r.sel_text, "error": r.sel_error,
                    "committed": r.expr.as_ref().map(|expr| expr.get_str()),
                    "count": r.sel.as_ref().map(|s| s.get_index_slice().len())
                })
            }).collect();
            json!({
                "id": m.id.0, "name": m.name, "expanded": m.reps_open, "visible": m.visible, "atoms": m.n_atoms,
                "frame": m.trajectory.current, "frames": m.trajectory.n_frames(),
                "playing": m.trajectory.playing, "loading": self.scene.loaders.contains_key(&m.id), "reps": reps,
                "selected_rep": m.selected_rep.and_then(|i| m.reps.get(i)).map(|r| r.id.0),
                "selection": m.pending.as_ref().map(|p| json!({"text": p.sel_text, "count": p.atoms.len()}))
            })
        }).collect();
        let groups: Vec<_> = self
            .scene
            .groups
            .iter()
            .map(|g| {
                json!({
                    "id": g.id.0, "name": g.name, "current": g.current, "visible": g.visible,
                    "members": g.members.iter().map(|id| id.0).collect::<Vec<_>>()
                })
            })
            .collect();
        let hover = self.hover_pick.and_then(|(mi, ri, id)| {
            let m = self.scene.molecules.get(mi)?;
            Some(json!({"mol": m.id.0, "rep": m.reps.get(ri)?.id.0, "atom": atom(m, id)?}))
        });
        let (undo, redo) = if self.draw.is_some() {
            (
                self.local_labels(false).into_iter().next(),
                self.local_labels(true).into_iter().next(),
            )
        } else {
            (
                (self.history.undo_len() > 0).then(|| self.history.undo_label(0).to_owned()),
                (self.history.redo_len() > 0).then(|| self.history.redo_label(0).to_owned()),
            )
        };
        json!({
            "camera": self.camera, "pose": self.view_pose(), "animating": self.preview.is_some(),
            "pixels_per_point": ctx.pixels_per_point(), "pointer": ctx.pointer_latest_pos().map(|p| [p.x,p.y]),
            "center_pick": self.center_pick, "pick": self.pick_mode, "scope": self.selection_mode,
            "panel": !self.side_panel_collapsed,
            "view_popup": self.settings_dialog.as_ref().is_some_and(|d| d.popup),
            "hover": hover, "undo": undo, "redo": redo, "drawing": self.draw.is_some(),
            "busy": self.agent_busy(), "loading": !self.loading_jobs.is_empty() || self.async_loading_active(),
            "status": self.status, "selected_mol": self.scene.selected_mol.and_then(|i| self.scene.molecules.get(i)).map(|m| m.id.0),
            "molecules": molecules, "groups": groups
        })
    }

    fn agent_busy(&self) -> bool {
        !self.loading_jobs.is_empty() || self.movie_job.is_some() || self.unobstructed_job.is_some()
    }

    fn agent_request(
        &mut self,
        req: Request,
        ctx: &egui::Context,
        input: &mut egui::RawInput,
    ) -> Result<Value, String> {
        use Request::*;
        match req {
            State => return Ok(self.agent_state(ctx)),
            Screenshot { .. } | Close => unreachable!(),
            Describe => {
                return serde_json::from_str(include_str!("agent/commands.json"))
                    .map_err(|e| e.to_string())
            }
            Settings => {
                return serde_json::to_value(self.current_settings()).map_err(|e| e.to_string())
            }
            Controls { gaps_only } => {
                return ctx.plugin::<self::Controls>().lock().inspect(gaps_only)
            }
            Control { id, action, value } => {
                let event = ctx
                    .plugin::<self::Controls>()
                    .lock()
                    .event(&id, &action, value)?;
                input.events.push(event);
                return Ok(Value::Null);
            }
            _ if self.agent_busy() && !matches!(req, Atoms { .. } | Input { .. }) => {
                return Err("viewer is busy; check state.busy".into())
            }
            Params { mol, rep, updates } => {
                let (mi, ri) = self.resolve_rep(mol, rep)?;
                self.set_rep_params(mi, ri, &updates)?;
            }
            Panel { visible } => self.set_ui_visibility(visible, self.selection_toolbar_visible),
            Expand { mol, rep, open } => {
                let mi = self.resolve_molecule(mol)?;
                if let Some(rep) = rep {
                    let (_, ri) = self.resolve_rep(mol, rep)?;
                    self.scene.molecules[mi].reps[ri].params_open = open;
                    if open {
                        self.scene.reveal_rep(mi, ri);
                    }
                } else {
                    self.scene.molecules[mi].reps_open = open;
                }
            }
            ViewPopup { on } => self.set_view_popup(on),
            CenterPick { on } => self.center_pick = on,
            Input {
                events,
                shift,
                ctrl,
                alt,
            } => {
                let mods = egui::Modifiers {
                    shift,
                    ctrl,
                    alt,
                    command: ctrl,
                    ..Default::default()
                };
                let mut pos = ctx.pointer_latest_pos();
                let events = events
                    .into_iter()
                    .map(|e| e.event(&mut pos, mods))
                    .collect::<Result<Vec<_>, _>>()?;
                input.events.extend(events);
                input.modifiers |= mods;
                return Ok(Value::Null);
            }
            View { step } => {
                self.animate_view(step)?;
            }
            Projection { name } => {
                self.set_projection(crate::script::command::parse_projection(&name)?)
            }
            Pick { mode, scope } => {
                self.selection_mode = scope;
                if self.pick_mode != mode {
                    self.pick_mode = mode;
                    self.on_pick_mode_changed();
                }
            }
            ClearSelection => self.clear_highlights(),
            Highlight { mol, text, combine } => {
                let mi = self.resolve_molecule(mol)?;
                let ids = self
                    .scene
                    .select(mi, &text)
                    .map_err(|e| match e {
                        scene::EvalError::Empty => "selection matched no atoms".to_string(),
                        scene::EvalError::Invalid { message, .. } => message,
                    })?
                    .into_svec()
                    .to_vec();
                let op = match combine {
                    Combine::Replace => {
                        self.clear_highlights();
                        LassoOp::Replace
                    }
                    Combine::Add => LassoOp::Add,
                    Combine::Subtract => LassoOp::Subtract,
                };
                self.scene.merge_into_pending(mi, ids, op);
            }
            Accept { mol } => {
                let mi = self.resolve_molecule(mol)?;
                if self.scene.molecules[mi].pending.is_none() {
                    return Err("no active selection".into());
                }
                self.accept_pending_into_draw(mi);
            }
            Atoms { mol, rep, offset } => {
                let m = &self.scene.molecules[self.resolve_molecule(mol)?];
                let ids = if let Some(rep) = rep {
                    m.reps[self.resolve_rep(mol, rep)?.1]
                        .sel
                        .as_ref()
                        .map(|s| s.get_index_slice())
                        .unwrap_or_default()
                } else {
                    m.pending
                        .as_ref()
                        .map(|p| p.atoms.as_slice())
                        .unwrap_or_default()
                };
                let atoms: Vec<_> = ids
                    .iter()
                    .skip(offset)
                    .take(512)
                    .map(|&i| atom(m, i))
                    .collect();
                return Ok(json!({"total":ids.len(),"atoms":atoms}));
            }
            Activate { mol, rep } => {
                let mi = self.resolve_molecule(mol)?;
                if let Some(rep) = rep {
                    let (_, ri) = self.resolve_rep(mol, rep)?;
                    self.scene.molecules[mi].selected_rep = Some(ri);
                    self.scene.reveal_rep(mi, ri);
                }
                self.scene.selected_mol = Some(mi);
            }
            AddRep {
                mol,
                text,
                style,
                color,
            } => {
                return self
                    .add_styled_rep(mol, &text, &style, &color)
                    .map(Value::from)
            }
            DeleteRep { mol, rep } => self.remove_rep_by_id(mol, rep)?,
            Select { mol, rep, text } => {
                let (m, r) = self.resolve_rep(mol, rep)?;
                self.set_rep_selection_text(m, r, &text)?;
            }
            Style { mol, rep, name } => {
                let (m, r) = self.resolve_rep(mol, rep)?;
                self.set_rep_style(m, r, &name)?;
            }
            Material { mol, rep, name } => {
                let (m, r) = self.resolve_rep(mol, rep)?;
                self.set_rep_material(m, r, &name)?;
            }
            Color { mol, rep, name } => {
                let (m, r) = self.resolve_rep(mol, rep)?;
                self.set_rep_color(m, r, &name)?;
            }
            Show {
                mol,
                rep: Some(rep),
                visible,
            } => self.set_rep_visible(mol, rep, visible)?,
            Show {
                mol,
                rep: None,
                visible,
            } => {
                let mi = self.resolve_molecule(mol)?;
                if let Some(group) = self.scene.molecules[mi].group {
                    let gi = self.resolve_group(group.0)?;
                    self.scene.groups[gi].visible = visible;
                    self.scene.apply_group_visibility(gi);
                } else {
                    self.set_molecule_visible(mi, visible)?;
                }
            }
            Member { group, index } => self.show_group_member(group, index)?,
            Frame { mol, index } => self.execute_command(Command::Frame {
                mol: self.resolve_molecule(mol)?,
                index,
            })?,
            Play { mol, on } => self.execute_command(Command::Play {
                mol: self.resolve_molecule(mol)?,
                on,
            })?,
            Load { path } => self.open_structure_path(&path),
            Trajectory {
                mol,
                path,
                from,
                to,
                stride,
            } => {
                self.stream_trajectory(
                    MolId(mol),
                    path,
                    LoadOptions {
                        from,
                        to,
                        stride: stride.map_or(1, |n| n.get()),
                    },
                )?;
            }
            OpenSession { path } => self.begin_session_load(path),
            SaveSession { path } => {
                self.write_session(&path)?;
                return Ok(json!(self.status));
            }
            Undo => self.pending_undo_n = Some(1),
            Redo => self.pending_redo_n = Some(1),
        }
        self.view_dirty = true;
        Ok(Value::Null)
    }

    fn clear_highlights(&mut self) {
        for m in &mut self.scene.molecules {
            if m.pending.is_some() {
                m.discard_pending_selection();
            }
        }
    }
}

fn atom(m: &scene::Molecule, i: usize) -> Option<Value> {
    let a = m.data.topology().get_atom(i)?;
    let p = m.render_state().coords.get(i)?;
    Some(
        json!({"index":i,"name":a.get_name(),"resname":a.get_resname(),"resid":a.get_resid(),"chain":a.get_chain(),"xyz_nm":[p.x,p.y,p.z]}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catalog_examples_are_valid_requests() {
        let catalog: Vec<Value> =
            serde_json::from_str(include_str!("agent/commands.json")).unwrap();
        let mut seen = std::collections::HashSet::new();
        for entry in &catalog {
            let example = &entry["example"];
            assert!(seen.insert(example["op"].as_str().unwrap()));
            assert!(!entry["check"].as_str().unwrap().is_empty());
            serde_json::from_value::<Request>(example.clone()).unwrap();
        }
    }

    #[test]
    fn control_actions_and_gaps_follow_egui_frames() {
        let ctx = egui::Context::default();
        ctx.add_plugin(Controls::default());
        let mut value = 2.0;
        let mut frame = |events| {
            let _ = ctx.run_ui(
                egui::RawInput {
                    events,
                    ..Default::default()
                },
                |ui| {
                    ui.add(egui::Slider::new(&mut value, 0.0..=10.0).text("Test"));
                    ui.add_enabled(false, egui::Button::new("Disabled"));
                },
            );
            ctx.plugin::<Controls>().lock().inspect(true).unwrap()
        };
        let controls = frame(vec![]);
        let find = |items: &Value, role: &str| {
            items
                .as_array()
                .unwrap()
                .iter()
                .find(|c| c["role"] == role)
                .unwrap()
                .clone()
        };
        let slider = find(&controls, "Slider");
        assert_eq!(slider["value"], 2.0);
        let id = slider["id"].as_str().unwrap();
        let plugin = ctx.plugin::<Controls>();
        assert!(plugin.lock().event(id, "set", Some(11.0)).is_err());
        assert!(plugin.lock().event("stale", "click", None).is_err());
        let button = find(&controls, "Button");
        assert!(plugin
            .lock()
            .event(button["id"].as_str().unwrap(), "click", None)
            .is_err());
        let event = plugin.lock().event(id, "set", Some(5.0)).unwrap();
        frame(vec![event]);
        assert_eq!(find(&frame(vec![]), "Slider")["value"], 5.0);
    }
}
