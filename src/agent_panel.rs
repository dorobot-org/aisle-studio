//! OctoSense-style push-layout Studio Agent panel (ADR 0003 Rev 4).
//!
//! Strictly no runtime switcher inside chat: active local runtime & model are
//! configured on the dedicated Local Agent Onboarding page and shown here only
//! as a read-only status pill alongside a compact gear button.
use dorobot_studio_core::{i18n, ui::frame};
use makepad_widgets::*;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AgentFeedItem {
    User {
        text: String,
        /// Where it was sent from, in English source text: "Scene · Red cube". Empty in
        /// conversations saved before messages carried it.
        context: String,
    },
    Tool {
        name: String,
        detail: String,
        warn: bool,
    },
    Assistant {
        speaker: String,
        text: String,
    },
    Preview {
        summary: String,
        applied: bool,
    },
    Approval {
        /// The host's id for the request, so Review can show this request and no other.
        request_id: String,
        title: String,
        status: String,
    },
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum AgentPaneAction {
    #[default]
    None,
    Send(String),
    QuickPrompt(String),
    ToggleDock,
    OpenSetup,
    Close,
    UndoApplied,
    /// Review on the approval row at this position of the conversation.
    ReviewApproval(usize),
}

script_mod! {
    use mod.prelude.widgets.*
    use mod.widgets.*

    mod.widgets.AgentPaneBase = #(AgentPane::register_widget(vm))

    let AgentTinyBtn = mod.widgets.ux.ToolButton{
        height: 24 min_height: 24
        padding: Inset{left: 5 right: 5 top: 0 bottom: 0}
        draw_text +: {
            text_style: mod.widgets.ux.FONT_MEDIUM{font_size: 10.5}
        }
    }

    let QuickChipBtn = mod.widgets.ux.ToolButton{
        height: 24 min_height: 24
        padding: Inset{left: 9 right: 9 top: 0 bottom: 0}
        draw_bg +: {
            pixel: fn() {
                let sdf = Sdf2d.viewport(self.pos * self.rect_size)
                sdf.box(0.5, 0.5, self.rect_size.x - 1.0, self.rect_size.y - 1.0, 11.5)
                let idle = mix(#x2B2E35, #xEEF1F6, self.light)
                let hov = mix(#x19334D, #xE2EEFF, self.light)
                let edge0 = mix(#x30343D, #xD9DDE5, self.light)
                let acc = mix(#x0A84FF, #x007AFF, self.light)
                sdf.fill_keep(mix(idle, hov, self.hover))
                sdf.stroke(mix(edge0, acc, max(self.hover, self.focus)), 1.0)
                return sdf.result
            }
        }
        draw_text +: {
            text_style: mod.widgets.ux.FONT_REGULAR{font_size: 10.5}
            get_color: fn() {
                let idle = mix(#xAEB5C2, #x4B525E, self.light)
                let hov = mix(#x64B5FF, #x0066CC, self.light)
                return mix(idle, hov, self.hover)
            }
        }
    }

    let AgentInput = TextInput{
        width: Fill height: 34 is_multiline: false
        padding: Inset{left: 10 right: 10 top: 7 bottom: 7}
        draw_text +: {
            text_style: mod.widgets.ux.FONT_REGULAR{font_size: 12.0}
        }
        draw_bg +: {
            light: instance(0.0)
            pixel: fn() {
                let sdf = Sdf2d.viewport(self.pos * self.rect_size)
                sdf.box(0.5, 0.5, self.rect_size.x - 1.0, self.rect_size.y - 1.0, 6.0)
                let fill = mix(#x1B1D22, #xFFFFFF, self.light)
                let edge0 = mix(#x30343D, #xD9DDE5, self.light)
                let acc = mix(#x0A84FF, #x007AFF, self.light)
                sdf.fill_keep(fill)
                sdf.stroke(mix(edge0, acc, self.focus), 1.1)
                return sdf.result
            }
        }
    }

    mod.widgets.AgentPane = set_type_default() do mod.widgets.AgentPaneBase{
        width: Fill height: Fill flow: Down spacing: 0
        show_bg: true
        draw_bg +: {
            light: instance(0.0)
            dock_bottom: instance(0.0)
            pixel: fn() {
                let p = self.pos * self.rect_size
                let base = mix(#x202227, #xF6F7F9, self.light)
                let acc = mix(#x0A84FF, #x007AFF, self.light)
                let left_edge = 1.0 - step(2.0, p.x)
                let top_edge = 1.0 - step(2.0, p.y)
                let border_mask = mix(left_edge, top_edge, self.dock_bottom)
                return mix(base, acc, border_mask)
            }
        }

        agent_header := View{
            width: Fill height: 40 flow: Right align: Align{y: 0.5}
            padding: Inset{left: 10 right: 8 top: 0 bottom: 0}
            spacing: 4
            show_bg: true
            draw_bg +: {
                light: instance(0.0)
                pixel: fn() {
                    let base = mix(#x202227, #xF6F7F9, self.light)
                    let edge = mix(#x2B2E36, #xDFE2E8, self.light)
                    let t = step(self.rect_size.y - 1.0, self.pos.y * self.rect_size.y)
                    return mix(base, edge, t)
                }
            }
            agent_star := Label{
                width: Fit height: Fit padding: 0 margin: 0 text: "✦"
                draw_text +: {
                    light: instance(0.0)
                    text_style: mod.widgets.ux.FONT_BOLD{font_size: 13.0}
                    get_color: fn() { return mix(#x0A84FF, #x007AFF, self.light) }
                }
            }
            agent_title := Label{
                width: Fit height: Fit padding: 0 margin: 0 max_lines: 1 text: "Studio Agent"
                draw_text +: {
                    light: instance(0.0)
                    text_style: mod.widgets.ux.FONT_BOLD{font_size: 12.0}
                    get_color: fn() { return mix(#xEEF0F4, #x1C1E23, self.light) }
                }
            }
            profile_pill := View{
                width: Fit height: 22 align: Align{x: 0.5 y: 0.5}
                padding: Inset{left: 14 right: 6 top: 0 bottom: 0}
                show_bg: true
                draw_bg +: {
                    light: instance(0.0)
                    connected: instance(1.0)
                    pixel: fn() {
                        let sdf = Sdf2d.viewport(self.pos * self.rect_size)
                        sdf.box(0.5, 0.5, self.rect_size.x - 1.0, self.rect_size.y - 1.0, 10.5)
                        sdf.fill_keep(mix(#x22242A, #xFFFFFF, self.light))
                        sdf.stroke(mix(#x30343D, #xD9DDE5, self.light), 1.0)
                        let good = mix(#x30D158, #x248A3D, self.light)
                        let off = mix(#x767E8E, #x9AA1AE, self.light)
                        sdf.circle(8.0, self.rect_size.y * 0.5, 2.7)
                        sdf.fill(mix(off, good, self.connected))
                        return sdf.result
                    }
                }
                profile_label := Label{
                    width: Fit height: Fit padding: 0 margin: 0 max_lines: 1 text: "Codex · gpt-5.4"
                    draw_text +: {
                        light: instance(0.0)
                        text_style: mod.widgets.ux.FONT_MEDIUM{font_size: 10.0}
                        get_color: fn() { return mix(#xAEB5C2, #x4B525E, self.light) }
                    }
                }
            }
            bottom_ctx_inline := Label{
                visible: false width: Fill height: Fit padding: 0 margin: 0 max_lines: 1 text_overflow: Ellipsis text: ""
                draw_text +: {
                    light: instance(0.0)
                    text_style: mod.widgets.ux.FONT_REGULAR{font_size: 10.5}
                    get_color: fn() { return mix(#x767E8E, #x7E8694, self.light) }
                }
            }
            header_spacer := View{width: Fill height: 1}
            btn_copy_chat := AgentTinyBtn{text: "Copy" a11y_name: "Copy full chat transcript"}
            btn_setup := AgentTinyBtn{text: "⚙" a11y_name: "Open Local Agent Onboarding"}
            btn_dock := AgentTinyBtn{text: "Dock ↓" a11y_name: "Toggle side or bottom dock"}
            btn_close := AgentTinyBtn{text: "✕" a11y_name: "Close Studio Agent panel"}
        }

        context_strip := View{
            width: Fill height: 28 flow: Right align: Align{y: 0.5}
            padding: Inset{left: 12 right: 12 top: 0 bottom: 0}
            spacing: 6
            show_bg: true
            draw_bg +: {
                light: instance(0.0)
                pixel: fn() {
                    let base = mix(#x22242A, #xFFFFFF, self.light)
                    let edge = mix(#x30343D, #xD9DDE5, self.light)
                    let t = step(self.rect_size.y - 1.0, self.pos.y * self.rect_size.y)
                    return mix(base, edge, t)
                }
            }
            ctx_label := Label{
                width: Fill max_lines: 1 text_overflow: Ellipsis text: "Context: Robot · Adora Nano"
                draw_text +: {
                    light: instance(0.0)
                    text_style: mod.widgets.ux.FONT_REGULAR{font_size: 10.5}
                    get_color: fn() { return mix(#xAEB5C2, #x4B525E, self.light) }
                }
            }
            policy_label := Label{
                width: Fit max_lines: 1 text: "Safe preview"
                draw_text +: {
                    light: instance(0.0)
                    text_style: mod.widgets.ux.FONT_MEDIUM{font_size: 10.5}
                    get_color: fn() { return mix(#x30D158, #x248A3D, self.light) }
                }
            }
        }

        chat_list := PortalList{
            width: Fill height: Fill
            flow: Down
            drag_scrolling: true
            auto_tail: true
            UserMsg := View{
                width: Fill height: Fit flow: Down
                padding: Inset{left: 28 right: 12 top: 4 bottom: 4}
                spacing: 2
                meta_row := View{
                    width: Fill height: Fit flow: Right align: Align{y: 0.5} spacing: 6
                    sent_from := Label{
                        width: Fill
                        max_lines: 1 text_overflow: Ellipsis text: ""
                        align: Align{x: 1.0}
                        draw_text +: {
                            light: instance(0.0)
                            text_style: mod.widgets.ux.FONT_REGULAR{font_size: 10.0}
                            get_color: fn() { return mix(#x8E95A3, #x6B7280, self.light) }
                        }
                    }
                    btn_copy_msg := AgentTinyBtn{
                        height: 18 min_height: 18
                        padding: Inset{left: 5 right: 5 top: 0 bottom: 0}
                        draw_text +: {
                            text_style: mod.widgets.ux.FONT_MEDIUM{font_size: 9.5}
                        }
                        text: "Copy"
                        a11y_name: "Copy message"
                    }
                }
                bubble := View{
                    width: Fill
                    height: Fit
                    padding: Inset{left: 11 right: 11 top: 8 bottom: 8}
                    show_bg: true
                    draw_bg +: {
                        light: instance(0.0)
                        pixel: fn() {
                            let sdf = Sdf2d.viewport(self.pos * self.rect_size)
                            sdf.box(0.5, 0.5, self.rect_size.x - 1.0, self.rect_size.y - 1.0, 8.0)
                            sdf.fill(mix(#x0A84FF, #x007AFF, self.light))
                            return sdf.result
                        }
                    }
                    body := Label{
                        width: Fill
                        text: ""
                        draw_text +: {
                            color: #xFFFFFF
                            text_style: mod.widgets.ux.FONT_REGULAR{font_size: 12.0}
                        }
                    }
                }
            }
            ToolRow := View{
                width: Fill height: Fit
                padding: Inset{left: 12 right: 12 top: 2 bottom: 2}
                card := View{
                    width: Fill height: Fit flow: Right align: Align{y: 0.0}
                    padding: Inset{left: 9 right: 9 top: 6 bottom: 6}
                    spacing: 8
                    show_bg: true
                    draw_bg +: {
                        light: instance(0.0)
                        pixel: fn() {
                            let sdf = Sdf2d.viewport(self.pos * self.rect_size)
                            sdf.box(0.5, 0.5, self.rect_size.x - 1.0, self.rect_size.y - 1.0, 6.0)
                            sdf.fill_keep(mix(#x1B1D22, #xFFFFFF, self.light))
                            sdf.stroke(mix(#x30343D, #xD9DDE5, self.light), 1.0)
                            return sdf.result
                        }
                    }
                    tool_name := Label{
                        width: Fit max_lines: 1 text: ""
                        draw_text +: {
                            light: instance(0.0)
                            text_style: mod.widgets.ux.FONT_MEDIUM{font_size: 10.5}
                            get_color: fn() { return mix(#xEEF0F4, #x1C1E23, self.light) }
                        }
                    }
                    tool_detail := Label{
                        width: Fill align: Align{x: 1.0 y: 0.0} text: ""
                        draw_text +: {
                            light: instance(0.0)
                            warn: instance(0.0)
                            text_style: mod.widgets.ux.FONT_MEDIUM{font_size: 10.5}
                            get_color: fn() {
                                let good = mix(#x30D158, #x248A3D, self.light)
                                let wn = mix(#xFF9F0A, #xB25E00, self.light)
                                return mix(good, wn, self.warn)
                            }
                        }
                    }
                }
            }
            AssistantMsg := View{
                width: Fill height: Fit
                padding: Inset{left: 12 right: 18 top: 4 bottom: 4}
                card := View{
                    width: Fill height: Fit flow: Down spacing: 4
                    padding: Inset{left: 11 right: 11 top: 8 bottom: 9}
                    show_bg: true
                    draw_bg +: {
                        light: instance(0.0)
                        pixel: fn() {
                            let sdf = Sdf2d.viewport(self.pos * self.rect_size)
                            sdf.box(0.5, 0.5, self.rect_size.x - 1.0, self.rect_size.y - 1.0, 8.0)
                            sdf.fill_keep(mix(#x22242A, #xFFFFFF, self.light))
                            sdf.stroke(mix(#x30343D, #xD9DDE5, self.light), 1.0)
                            return sdf.result
                        }
                    }
                    speaker_row := View{
                        width: Fill height: Fit flow: Right align: Align{y: 0.5} spacing: 6
                        speaker := Label{
                            width: Fill max_lines: 1 text: "Studio Agent"
                            draw_text +: {
                                light: instance(0.0)
                                text_style: mod.widgets.ux.FONT_BOLD{font_size: 10.0}
                                get_color: fn() { return mix(#x9DA4B2, #x6E7685, self.light) }
                            }
                        }
                        btn_copy_msg := AgentTinyBtn{
                            height: 18 min_height: 18
                            padding: Inset{left: 5 right: 5 top: 0 bottom: 0}
                            draw_text +: {
                                text_style: mod.widgets.ux.FONT_MEDIUM{font_size: 9.5}
                            }
                            text: "Copy"
                            a11y_name: "Copy message"
                        }
                    }
                    body := Label{
                        width: Fill text: ""
                        draw_text +: {
                            light: instance(0.0)
                            text_style: mod.widgets.ux.FONT_REGULAR{font_size: 12.0}
                            get_color: fn() { return mix(#xEEF0F4, #x1C1E23, self.light) }
                        }
                    }
                }
            }
            PreviewCard := View{
                width: Fill height: Fit
                padding: Inset{left: 12 right: 12 top: 4 bottom: 4}
                card := View{
                    width: Fill height: Fit flow: Down spacing: 7
                    padding: Inset{left: 11 right: 11 top: 9 bottom: 9}
                    show_bg: true
                    draw_bg +: {
                        light: instance(0.0)
                        applied: instance(1.0)
                        pixel: fn() {
                            let sdf = Sdf2d.viewport(self.pos * self.rect_size)
                            sdf.box(0.5, 0.5, self.rect_size.x - 1.0, self.rect_size.y - 1.0, 8.0)
                            let bg_ok = mix(#x152F21, #xE7F6EC, self.light)
                            let ed_ok = mix(#x286640, #x8CD2A3, self.light)
                            let bg_pr = mix(#x182C42, #xE7F1FF, self.light)
                            let ed_pr = mix(#x2A5B8E, #x95C0F9, self.light)
                            sdf.fill_keep(mix(bg_pr, bg_ok, self.applied))
                            sdf.stroke(mix(ed_pr, ed_ok, self.applied), 1.0)
                            return sdf.result
                        }
                    }
                    summary := Label{
                        width: Fill text: ""
                        draw_text +: {
                            light: instance(0.0)
                            applied: instance(1.0)
                            text_style: mod.widgets.ux.FONT_MEDIUM{font_size: 11.5}
                            get_color: fn() {
                                let good = mix(#x4DE073, #x1D7A34, self.light)
                                let pr = mix(#x7CC4FF, #x0060CC, self.light)
                                return mix(pr, good, self.applied)
                            }
                        }
                    }
                    View{
                        width: Fill height: Fit flow: Right spacing: 6
                        btn_undo := AgentTinyBtn{text: "↶ Undo"}
                    }
                }
            }
            ApprovalRow := View{
                width: Fill height: Fit
                padding: Inset{left: 12 right: 12 top: 4 bottom: 10}
                card := View{
                    width: Fill height: Fit flow: Right align: Align{y: 0.5} spacing: 8
                    padding: Inset{left: 10 right: 10 top: 8 bottom: 8}
                    show_bg: true
                    draw_bg +: {
                        light: instance(0.0)
                        pixel: fn() {
                            let sdf = Sdf2d.viewport(self.pos * self.rect_size)
                            sdf.box(0.5, 0.5, self.rect_size.x - 1.0, self.rect_size.y - 1.0, 8.0)
                            sdf.fill_keep(mix(#x332512, #xFEF3E0, self.light))
                            sdf.stroke(mix(#x8F5E1A, #xE0A34D, self.light), 1.0)
                            return sdf.result
                        }
                    }
                    title := Label{
                        width: Fill text: ""
                        draw_text +: {
                            light: instance(0.0)
                            text_style: mod.widgets.ux.FONT_MEDIUM{font_size: 11.5}
                            get_color: fn() { return mix(#xFFB340, #x9E5200, self.light) }
                        }
                    }
                    btn_review := AgentTinyBtn{text: "Review"}
                }
            }
        }

        quick_row := View{
            width: Fill height: Fit flow: Right spacing: 6 align: Align{y: 0.5}
            padding: Inset{left: 12 right: 12 top: 6 bottom: 2}
            show_bg: true
            draw_bg +: {
                light: instance(0.0)
                pixel: fn() {
                    let base = mix(#x202227, #xF6F7F9, self.light)
                    let edge = mix(#x2B2E36, #xDFE2E8, self.light)
                    let top = 1.0 - step(1.0, self.pos.y * self.rect_size.y)
                    return mix(base, edge, top)
                }
            }
            qchip_1 := QuickChipBtn{text: "✦ Inspect URDF joints"}
            qchip_2 := QuickChipBtn{text: "✦ Check robot setup"}
        }

        composer_row := View{
            width: Fill height: Fit flow: Right spacing: 6 align: Align{y: 0.5}
            padding: Inset{left: 12 right: 12 top: 6 bottom: 10}
            chat_input := AgentInput{
                empty_text: "Ask Studio Agent…"
            }
            btn_send := mod.widgets.ux.PrimaryButton{
                height: 34 min_height: 34
                padding: Inset{left: 13 right: 13 top: 0 bottom: 0}
                text: "Send"
            }
        }
    }
}

#[derive(Script, ScriptHook, Widget)]
pub struct AgentPane {
    #[deref]
    view: View,
    #[rust]
    items: Vec<AgentFeedItem>,
    #[rust]
    quick_prompts: [String; 2],
    #[rust]
    dock_bottom: bool,
    #[rust]
    applied_theme_rev: u64,
    #[rust]
    synced_once: bool,
    #[rust]
    last_connected: bool,
    #[rust]
    last_light: f64,
    #[rust]
    last_dock_label: String,
    #[rust]
    last_profile_badge: String,
    #[rust]
    last_side_ctx: String,
    #[rust]
    last_policy_text: String,
    #[rust]
    last_bottom_ctx: String,
    #[rust]
    last_qchip_1: String,
    #[rust]
    last_qchip_2: String,
    #[rust]
    last_qchip_2_visible: bool,
    #[rust]
    last_copy_chat_label: String,
    #[rust]
    copied_chat_until: Option<std::time::Instant>,
    #[rust]
    copied_msg: Option<(usize, std::time::Instant)>,
}

/// Writes arbitrarily large UTF-8 text reliably to the OS clipboard.
/// On macOS, Makepad HAL's `ClipSet` ring command uses deprecated `NSStringPboardType` without
/// `clearContents` and can silently drop large chat transcripts; piping directly to `/usr/bin/pbcopy`
/// with UTF-8 locale writes standard `public.utf8-plain-text` of any length reliably.
fn copy_text_to_clipboard(cx: &mut Cx, text: &str) {
    #[cfg(target_os = "macos")]
    {
        use std::io::Write;
        use std::process::{Command, Stdio};
        if let Ok(mut child) = Command::new("/usr/bin/pbcopy")
            .env("LANG", "en_US.UTF-8")
            .env("LC_ALL", "en_US.UTF-8")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
        {
            let wrote = child
                .stdin
                .take()
                .map(|mut stdin| stdin.write_all(text.as_bytes()).is_ok())
                .unwrap_or(false);
            if wrote && child.wait().is_ok_and(|st| st.success()) {
                return;
            }
        }
    }
    cx.copy_to_clipboard(text);
}

fn format_chat_transcript(items: &[AgentFeedItem]) -> String {
    let mut blocks = Vec::with_capacity(items.len());
    for item in items {
        match item {
            AgentFeedItem::User { text, context } => {
                if context.is_empty() {
                    blocks.push(format!("User:\n{text}"));
                } else {
                    blocks.push(format!("User ({context}):\n{text}"));
                }
            }
            AgentFeedItem::Assistant { speaker, text } => {
                blocks.push(format!("{speaker}:\n{text}"));
            }
            AgentFeedItem::Tool { name, detail, warn } => {
                let tag = if *warn { "[WARN]" } else { "[TOOL]" };
                blocks.push(format!("{tag} {name}: {detail}"));
            }
            AgentFeedItem::Preview { summary, applied } => {
                let tag = if *applied { "[APPLIED]" } else { "[PREVIEW]" };
                blocks.push(format!("{tag} {summary}"));
            }
            AgentFeedItem::Approval { title, status, .. } => {
                blocks.push(format!("[APPROVAL] {title} ({status})"));
            }
        }
    }
    blocks.join("\n\n")
}

impl Widget for AgentPane {
    fn handle_event(&mut self, cx: &mut Cx, event: &Event, scope: &mut Scope) {
        if !self.view.visible {
            return;
        }
        let uid = self.widget_uid();
        let actions = cx.capture_actions(|cx| self.view.handle_event(cx, event, scope));

        if self.view.button(cx, ids!(btn_copy_chat)).clicked(&actions) {
            let transcript = format_chat_transcript(&self.items);
            if !transcript.is_empty() {
                copy_text_to_clipboard(cx, &transcript);
                self.copied_chat_until =
                    Some(std::time::Instant::now() + std::time::Duration::from_secs(2));
                let lbl = i18n::tr("Copied ✓");
                self.last_copy_chat_label = lbl.clone();
                self.view.button(cx, ids!(btn_copy_chat)).set_text(cx, &lbl);
                self.view.redraw(cx);
            }
        }
        if self.view.button(cx, ids!(btn_setup)).clicked(&actions) {
            cx.widget_action(uid, AgentPaneAction::OpenSetup);
        }
        if self.view.button(cx, ids!(btn_dock)).clicked(&actions) {
            cx.widget_action(uid, AgentPaneAction::ToggleDock);
        }
        if self.view.button(cx, ids!(btn_close)).clicked(&actions) {
            cx.widget_action(uid, AgentPaneAction::Close);
        }
        if self.view.button(cx, ids!(qchip_1)).clicked(&actions) {
            if !self.quick_prompts[0].is_empty() {
                cx.widget_action(uid, AgentPaneAction::QuickPrompt(self.quick_prompts[0].clone()));
            }
        }
        if self.view.button(cx, ids!(qchip_2)).clicked(&actions) {
            if !self.quick_prompts[1].is_empty() {
                cx.widget_action(uid, AgentPaneAction::QuickPrompt(self.quick_prompts[1].clone()));
            }
        }
        let submitted = self.view.button(cx, ids!(btn_send)).clicked(&actions)
            || self.view.text_input(cx, ids!(chat_input)).returned(&actions).is_some();
        if submitted {
            let input = self.view.text_input(cx, ids!(chat_input));
            let text = input.text().trim().to_owned();
            if !text.is_empty() {
                input.set_text(cx, "");
                cx.widget_action(uid, AgentPaneAction::Send(text));
            }
        }

        // Check buttons inside PortalList rows.
        let list = self.view.portal_list(cx, ids!(chat_list));
        for (item_id, item) in list.items_with_actions(&actions) {
            if item.button(cx, ids!(btn_copy_msg)).clicked(&actions) {
                if let Some(entry) = self.items.get(item_id) {
                    let text = match entry {
                        AgentFeedItem::User { text, .. } => text.clone(),
                        AgentFeedItem::Assistant { text, .. } => text.clone(),
                        AgentFeedItem::Tool { name, detail, .. } => format!("{name}: {detail}"),
                        AgentFeedItem::Preview { summary, .. } => summary.clone(),
                        AgentFeedItem::Approval { title, status, .. } => {
                            format!("{title} ({status})")
                        }
                    };
                    if !text.is_empty() {
                        copy_text_to_clipboard(cx, &text);
                        self.copied_msg = Some((
                            item_id,
                            std::time::Instant::now() + std::time::Duration::from_secs(2),
                        ));
                        self.view.redraw(cx);
                    }
                }
            }
            if item.button(cx, ids!(btn_undo)).clicked(&actions) {
                cx.widget_action(uid, AgentPaneAction::UndoApplied);
            }
            if item.button(cx, ids!(btn_review)).clicked(&actions) {
                cx.widget_action(uid, AgentPaneAction::ReviewApproval(item_id));
            }
        }
        cx.extend_actions(actions);
    }

    fn draw_walk(&mut self, cx: &mut Cx2d, scope: &mut Scope, walk: Walk) -> DrawStep {
        let light = frame::light_mode();
        let rev = frame::theme_revision();
        if self.applied_theme_rev != rev {
            self.applied_theme_rev = rev;
            let dock_f = if self.dock_bottom { 1.0 } else { 0.0 };
            script_apply_eval!(cx, self.view, {draw_bg +: {light: #(light), dock_bottom: #(dock_f)}});
            frame::apply_light_in(
                cx,
                &mut self.view,
                &[
                    (ids!(agent_header), frame::Themed::Bg),
                    (ids!(agent_star), frame::Themed::Text),
                    (ids!(agent_title), frame::Themed::Text),
                    (ids!(profile_pill), frame::Themed::Bg),
                    (ids!(profile_label), frame::Themed::Text),
                    (ids!(bottom_ctx_inline), frame::Themed::Text),
                    (ids!(btn_copy_chat), frame::Themed::Both),
                    (ids!(btn_setup), frame::Themed::Both),
                    (ids!(btn_dock), frame::Themed::Both),
                    (ids!(btn_close), frame::Themed::Both),
                    (ids!(context_strip), frame::Themed::Bg),
                    (ids!(ctx_label), frame::Themed::Text),
                    (ids!(policy_label), frame::Themed::Text),
                    (ids!(quick_row), frame::Themed::Bg),
                    (ids!(qchip_1), frame::Themed::Both),
                    (ids!(qchip_2), frame::Themed::Both),
                    (ids!(chat_input), frame::Themed::Bg),
                    (ids!(btn_send), frame::Themed::Both),
                ],
                light,
            );
        }
        while let Some(step) = self.view.draw_walk(cx, scope, walk).step() {
            if let Some(mut list) = step.borrow_mut::<PortalList>() {
                let count = self.items.len();
                list.set_item_range(cx, 0, count);
                while let Some(k) = list.next_visible_item(cx) {
                    if k >= count {
                        continue;
                    }
                    match &self.items[k] {
                        AgentFeedItem::User { text, context } => {
                            let row = list.item(cx, k, id!(UserMsg));
                            let mut bubble = row.widget(cx, ids!(bubble));
                            script_apply_eval!(cx, bubble, {draw_bg +: {light: #(light)}});
                            // The page name is translated; what was selected stays as written.
                            let (page, rest) = crate::agent_context::split_caption(context);
                            let mut from = row.widget(cx, ids!(sent_from));
                            script_apply_eval!(cx, from, {draw_text +: {light: #(light)}});
                            row.label(cx, ids!(sent_from)).set_text(
                                cx,
                                &if context.is_empty() {
                                    String::new()
                                } else {
                                    format!("{}{rest}", i18n::tr(page))
                                },
                            );
                            let mut cp_btn = row.widget(cx, ids!(btn_copy_msg));
                            script_apply_eval!(cx, cp_btn, {draw_bg +: {light: #(light)} draw_text +: {light: #(light)}});
                            let copied = self
                                .copied_msg
                                .is_some_and(|(idx, until)| idx == k && std::time::Instant::now() < until);
                            row.button(cx, ids!(btn_copy_msg))
                                .set_text(cx, &i18n::tr(if copied { "Copied ✓" } else { "Copy" }));
                            row.label(cx, ids!(body)).set_text(cx, text);
                            row.draw_all(cx, &mut Scope::empty());
                        }
                        AgentFeedItem::Tool { name, detail, warn } => {
                            let row = list.item(cx, k, id!(ToolRow));
                            let mut card = row.widget(cx, ids!(card));
                            script_apply_eval!(cx, card, {draw_bg +: {light: #(light)}});
                            let mut tn = row.widget(cx, ids!(tool_name));
                            script_apply_eval!(cx, tn, {draw_text +: {light: #(light)}});
                            let w_f = if *warn { 1.0 } else { 0.0 };
                            let mut td = row.widget(cx, ids!(tool_detail));
                            script_apply_eval!(cx, td, {draw_text +: {light: #(light), warn: #(w_f)}});
                            row.label(cx, ids!(tool_name)).set_text(cx, &i18n::tr(name));
                            let prefix = if *warn { "⚠ " } else { "✓ " };
                            row.label(cx, ids!(tool_detail)).set_text(cx, &format!("{prefix}{}", i18n::tr(detail)));
                            row.draw_all(cx, &mut Scope::empty());
                        }
                        AgentFeedItem::Assistant { speaker, text } => {
                            let row = list.item(cx, k, id!(AssistantMsg));
                            let mut card = row.widget(cx, ids!(card));
                            script_apply_eval!(cx, card, {draw_bg +: {light: #(light)}});
                            let mut sp = row.widget(cx, ids!(speaker));
                            script_apply_eval!(cx, sp, {draw_text +: {light: #(light)}});
                            let mut cp_btn = row.widget(cx, ids!(btn_copy_msg));
                            script_apply_eval!(cx, cp_btn, {draw_bg +: {light: #(light)} draw_text +: {light: #(light)}});
                            let copied = self
                                .copied_msg
                                .is_some_and(|(idx, until)| idx == k && std::time::Instant::now() < until);
                            row.button(cx, ids!(btn_copy_msg))
                                .set_text(cx, &i18n::tr(if copied { "Copied ✓" } else { "Copy" }));
                            let mut bd = row.widget(cx, ids!(body));
                            script_apply_eval!(cx, bd, {draw_text +: {light: #(light)}});
                            row.label(cx, ids!(speaker)).set_text(cx, &i18n::tr(speaker));
                            let clean = i18n::tr(text).replace("**", "").replace('`', "");
                            row.label(cx, ids!(body)).set_text(cx, &clean);
                            row.draw_all(cx, &mut Scope::empty());
                        }
                        AgentFeedItem::Preview { summary, applied } => {
                            let row = list.item(cx, k, id!(PreviewCard));
                            let ap_f = if *applied { 1.0 } else { 0.0 };
                            let mut card = row.widget(cx, ids!(card));
                            script_apply_eval!(cx, card, {draw_bg +: {light: #(light), applied: #(ap_f)}});
                            let mut sm = row.widget(cx, ids!(summary));
                            script_apply_eval!(cx, sm, {draw_text +: {light: #(light), applied: #(ap_f)}});
                            let mut btn = row.widget(cx, ids!(btn_undo));
                            script_apply_eval!(cx, btn, {draw_bg +: {light: #(light)} draw_text +: {light: #(light)}});
                            let head = if *applied {
                                format!("✓ {} · {summary}", i18n::tr("Applied"))
                            } else {
                                format!("● {} · {summary}", i18n::tr("Preview"))
                            };
                            row.label(cx, ids!(summary)).set_text(cx, &head);
                            row.button(cx, ids!(btn_undo)).set_text(
                                cx,
                                &i18n::tr(if *applied { "↶ Undo" } else { "Apply" }),
                            );
                            row.draw_all(cx, &mut Scope::empty());
                        }
                        AgentFeedItem::Approval { title, status, .. } => {
                            let row = list.item(cx, k, id!(ApprovalRow));
                            let mut card = row.widget(cx, ids!(card));
                            script_apply_eval!(cx, card, {draw_bg +: {light: #(light)}});
                            let mut tl = row.widget(cx, ids!(title));
                            script_apply_eval!(cx, tl, {draw_text +: {light: #(light)}});
                            let mut btn = row.widget(cx, ids!(btn_review));
                            script_apply_eval!(cx, btn, {draw_bg +: {light: #(light)} draw_text +: {light: #(light)}});
                            row.label(cx, ids!(title)).set_text(cx, &format!("⚠ {} · {}", i18n::tr(title), i18n::tr(status)));
                            row.button(cx, ids!(btn_review)).set_text(cx, &i18n::tr("Review"));
                            row.draw_all(cx, &mut Scope::empty());
                        }
                    }
                }
            }
        }
        DrawStep::done()
    }
}

impl AgentPaneRef {
    pub fn action(&self, actions: &Actions) -> AgentPaneAction {
        if let Some(item) = actions.find_widget_action(self.widget_uid()) {
            item.cast()
        } else {
            AgentPaneAction::None
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn sync_state(
        &self,
        cx: &mut Cx,
        dock_bottom: bool,
        connected: bool,
        profile_badge: &str,
        context_text: &str,
        policy_text: &str,
        quick_prompts: [&str; 2],
        items: &[AgentFeedItem],
    ) {
        let Some(mut inner) = self.borrow_mut() else {
            return;
        };
        if !inner.view.visible {
            inner.view.set_visible(cx, true);
        }
        let first = !inner.synced_once;
        inner.synced_once = true;
        let dock_changed = first || inner.dock_bottom != dock_bottom;
        inner.dock_bottom = dock_bottom;
        let light = frame::light_mode();
        let light_changed = first || (inner.last_light - light).abs() > f64::EPSILON;
        inner.last_light = light;
        let conn_changed = first || inner.last_connected != connected;
        inner.last_connected = connected;
        let dock_f = if dock_bottom { 1.0 } else { 0.0 };
        if dock_changed || light_changed {
            script_apply_eval!(cx, inner.view, {
                draw_bg +: {light: #(light), dock_bottom: #(dock_f)}
            });
        }
        if conn_changed || light_changed {
            let conn_f = if connected { 1.0 } else { 0.0 };
            let mut pill = inner.view.widget(cx, ids!(profile_pill));
            script_apply_eval!(cx, pill, {draw_bg +: {light: #(light), connected: #(conn_f)}});
        }
        if first || inner.last_profile_badge != profile_badge {
            inner.last_profile_badge.clear();
            inner.last_profile_badge.push_str(profile_badge);
            inner.view.label(cx, ids!(profile_label)).set_text(cx, profile_badge);
        }
        // Hide the profile pill in the narrow side-dock header so [⚙] [Dock] [✕] never clip
        // in EN or zh-CN; surface the active agent profile cleanly in the context strip instead.
        if dock_changed {
            inner.view.widget(cx, ids!(profile_pill)).set_visible(cx, dock_bottom);
            inner.view.widget(cx, ids!(context_strip)).set_visible(cx, !dock_bottom);
            inner.view.widget(cx, ids!(bottom_ctx_inline)).set_visible(cx, dock_bottom);
            inner.view.widget(cx, ids!(header_spacer)).set_visible(cx, !dock_bottom);
        }
        // Page and selection first, the agent after them: when the narrow dock has to cut the
        // line, what the next message is about stays readable. Offline goes first instead, so
        // the cut never hides why a message would get no answer.
        let side_ctx = if connected {
            format!("{context_text} · ● {profile_badge}")
        } else {
            format!("○ {profile_badge} · {context_text}")
        };
        if first || inner.last_side_ctx != side_ctx {
            inner.last_side_ctx = side_ctx.clone();
            inner.view.label(cx, ids!(ctx_label)).set_text(cx, &side_ctx);
        }
        if first || inner.last_policy_text != policy_text {
            inner.last_policy_text.clear();
            inner.last_policy_text.push_str(policy_text);
            inner.view.label(cx, ids!(policy_label)).set_text(cx, policy_text);
        }
        let bottom_ctx = format!("|  {context_text}  ·  {policy_text}");
        if first || inner.last_bottom_ctx != bottom_ctx {
            inner.last_bottom_ctx = bottom_ctx.clone();
            inner.view.label(cx, ids!(bottom_ctx_inline)).set_text(cx, &bottom_ctx);
        }
        let dock_label = i18n::tr(if dock_bottom { "Dock →" } else { "Dock ↓" });
        if first || inner.last_dock_label != dock_label {
            inner.last_dock_label = dock_label.clone();
            inner.view.button(cx, ids!(btn_dock)).set_text(cx, &dock_label);
        }
        inner.quick_prompts = [quick_prompts[0].to_owned(), quick_prompts[1].to_owned()];
        let q1 = format!("✦ {}", quick_prompts[0]);
        if first || inner.last_qchip_1 != q1 {
            inner.last_qchip_1 = q1.clone();
            inner.view.button(cx, ids!(qchip_1)).set_text(cx, &q1);
        }
        let q2 = format!("✦ {}", quick_prompts[1]);
        if first || inner.last_qchip_2 != q2 {
            inner.last_qchip_2 = q2.clone();
            inner.view.button(cx, ids!(qchip_2)).set_text(cx, &q2);
        }
        let q2_vis = !quick_prompts[1].is_empty();
        if first || inner.last_qchip_2_visible != q2_vis {
            inner.last_qchip_2_visible = q2_vis;
            inner.view.widget(cx, ids!(qchip_2)).set_visible(cx, q2_vis);
        }

        let now = std::time::Instant::now();
        let chat_copied = inner
            .copied_chat_until
            .is_some_and(|until| now < until);
        if !chat_copied {
            inner.copied_chat_until = None;
        }
        let copy_chat_lbl = i18n::tr(if chat_copied { "Copied ✓" } else { "Copy" });
        if first || inner.last_copy_chat_label != copy_chat_lbl {
            inner.last_copy_chat_label = copy_chat_lbl.clone();
            inner
                .view
                .button(cx, ids!(btn_copy_chat))
                .set_text(cx, &copy_chat_lbl);
        }
        if inner
            .copied_msg
            .is_some_and(|(_, until)| now >= until)
        {
            inner.copied_msg = None;
            inner.view.redraw(cx);
        }

        let prev_len = inner.items.len();
        let items_changed = inner.items != items;
        if items_changed {
            inner.items = items.to_vec();
        }
        if (items_changed || dock_changed) && !inner.items.is_empty() {
            let last = inner.items.len().saturating_sub(1);
            let list = inner.view.portal_list(cx, ids!(chat_list));
            if first || dock_changed || inner.items.len() > prev_len {
                list.set_tail_range(true);
            }
            list.keep_index_visible(cx, last);
            inner.view.redraw(cx);
        }
    }

    pub fn force_theme_refresh(&self, cx: &mut Cx) {
        if let Some(mut inner) = self.borrow_mut() {
            inner.applied_theme_rev = 0;
            inner.view.redraw(cx);
        }
    }
}
