//! Shared controls and unified AISLE Menu + Compact Ribbon primitives across all 5 Studio stages.
use dorobot_studio_plugin::*;

/// Sync a `RibbonBtn`'s selected pill state, dark/light theme, and matching SVG icon tint.
pub fn sync_ribbon_btn(cx: &mut Cx, button: &WidgetRef, selected: bool, light: f64) {
    if button.is_empty() {
        return;
    }
    let on = if selected { 1.0 } else { 0.0 };
    let icon_col = if selected {
        if light > 0.5 {
            vec4(0.0, 0.400, 0.800, 1.0) // #0066CC
        } else {
            vec4(0.392, 0.710, 1.0, 1.0) // #64B5FF
        }
    } else if light > 0.5 {
        vec4(0.294, 0.322, 0.369, 1.0) // #4B525E
    } else {
        vec4(0.784, 0.812, 0.855, 1.0) // #C8CFD9
    };
    let mut b = button.clone();
    script_apply_eval!(cx, b, {
        draw_bg +: { on: #(on) light: #(light) }
        draw_text +: { on: #(on) light: #(light) }
        draw_icon +: { color: #(icon_col) }
    });
}

/// Sync a `RibbonMenu` dropdown's dark/light theme colors.
pub fn sync_ribbon_menu(cx: &mut Cx, menu: &WidgetRef, light: f64) {
    if menu.is_empty() {
        return;
    }
    let mut m = menu.clone();
    script_apply_eval!(cx, m, {
        draw_bg +: { light: #(light) }
        draw_text +: { light: #(light) }
    });
}

/// Sync a `RibbonPrimary` accent CTA button's dark/light theme colors (white icon when enabled).
pub fn sync_ribbon_primary(cx: &mut Cx, button: &WidgetRef, light: f64) {
    if button.is_empty() {
        return;
    }
    let mut b = button.clone();
    script_apply_eval!(cx, b, {
        draw_bg +: { light: #(light) on_air: 0.0 pulse: 0.0 }
        draw_text +: { light: #(light) }
        draw_icon +: { color: #(vec4(1.0, 1.0, 1.0, 1.0)) }
    });
}

/// Sync a `RibbonPrimary` button in broadcast ON AIR red pulsing mode (when a live sim is running)
/// or standard accent mode when idle.
pub fn sync_ribbon_on_air(cx: &mut Cx, button: &WidgetRef, on_air: bool, pulse: f64, light: f64) {
    if button.is_empty() {
        return;
    }
    let air = if on_air { 1.0 } else { 0.0 };
    let mut b = button.clone();
    script_apply_eval!(cx, b, {
        draw_bg +: { light: #(light) on_air: #(air) pulse: #(pulse) }
        draw_text +: { light: #(light) }
        draw_icon +: { color: #(vec4(1.0, 1.0, 1.0, 1.0)) }
    });
}

script_mod! {
    use mod.prelude.widgets.*
    use mod.widgets.*

    let AisleChoiceBase = DropDownFlat{
        height: 34
        padding: Inset{left: 11 right: 26 top: 4 bottom: 4}
        margin: 0.0
        popup_menu:PopupMenu{
            width:Fit{max:FitBound.Rel{base:Base.Full factor:0.94}}
            padding:4 draw_bg.border_radius:5.
            menu_item:PopupMenuItem{
                padding:Inset{left:16 right:14 top:5 bottom:5}
                draw_bg.border_radius:3.
            }
        }
        draw_bg +: {
            light: instance(0.0)
            pixel: fn() {
                let sdf = Sdf2d.viewport(self.pos * self.rect_size)
                sdf.box(0.5, 0.5, self.rect_size.x - 1.0, self.rect_size.y - 1.0, 4.0)
                let idle = mix(#x2B2E35, #xFFFFFF, self.light)
                let dis = mix(#x23252A, #xF3F5F8, self.light)
                let hov = mix(#x333740, #xF2F5FA, self.light)
                let base = mix(idle, dis, self.disabled)
                let face = mix(base, hov, self.hover * (1.0 - self.disabled))
                let edge0 = mix(#x3E424B, #xD1D1D6, self.light)
                let accent = mix(#x0A84FF, #x007AFF, self.light)
                let edge = mix(edge0, accent, max(self.focus, self.active) * (1.0 - self.disabled))
                sdf.fill_keep(face)
                sdf.stroke(edge, 1.0)
                let x = self.rect_size.x - 13.0
                let y = self.rect_size.y * 0.5
                sdf.move_to(x - 3.5, y - 1.6)
                sdf.line_to(x, y + 1.8)
                sdf.line_to(x + 3.5, y - 1.6)
                let chev_idle = mix(#xB8BEC9, #x555D6A, self.light)
                let chev_dis = mix(#x6E7480, #xA0A6B0, self.light)
                sdf.stroke(mix(chev_idle, chev_dis, self.disabled), 1.3)
                return sdf.result
            }
        }
        draw_text +: {
            text_style: mod.widgets.ux.TEXT_BODY{}
        }
    }
    mod.widgets.AisleChoice = AisleChoiceBase{
        draw_bg +: { light: mod.widgets.ux.LIGHT }
    }

    // ------------------------------------------------------------------------
    // Unified AISLE Menu + Compact Ribbon Design System (36px desktop strip)
    // ------------------------------------------------------------------------

    mod.widgets.RibbonBar = View{
        width: Fill height: 36 flow: Right spacing: 4.0 align: Align{y: 0.5}
        padding: Inset{left: 10 right: 12 top: 0 bottom: 0}
        show_bg: true
        draw_bg +: {
            light: mod.widgets.ux.LIGHT
            pixel: fn() {
                let base = mix(#x202227, #xF6F7F9, self.light)
                let edge = mix(#x2E313A, #xDCE0E8, self.light)
                let t = step(self.rect_size.y - 1.0, self.pos.y * self.rect_size.y)
                return mix(base, edge, t)
            }
        }
    }

    mod.widgets.RibbonSep = View{
        width: 1 height: 18
        margin: Inset{left: 4 right: 4 top: 0 bottom: 0}
        show_bg: true
        draw_bg +: {
            light: mod.widgets.ux.LIGHT
            pixel: fn() {
                return mix(#x363942, #xD1D1D6, self.light)
            }
        }
    }

    mod.widgets.RibbonMenu = DropDownFlat{
        width: Fit height: 27 min_height: 27
        padding: Inset{left: 9 right: 20 top: 0 bottom: 0}
        margin: 0.0
        popup_menu_position: #(dorobot_studio_plugin::drop_down::PopupMenuPosition::BelowInput)
        popup_menu: PopupMenu{
            width: Fit{max: FitBound.Rel{base: Base.Full factor: 0.94}}
            padding: 4 draw_bg.border_radius: 7.0
            menu_item: PopupMenuItem{
                padding: Inset{left: 14 right: 14 top: 5 bottom: 5}
                draw_bg.border_radius: 4.0
            }
        }
        draw_bg +: {
            light: mod.widgets.ux.LIGHT
            pixel: fn() {
                let sdf = Sdf2d.viewport(self.pos * self.rect_size)
                sdf.box(0.5, 0.5, self.rect_size.x - 1.0, self.rect_size.y - 1.0, 6.0)
                let base = mix(#x202227, #xF6F7F9, self.light)
                let hov = mix(#x2B2F39, #xEAEFF6, self.light)
                let act = mix(#x19314A, #xE2EEFF, self.light)
                let face = mix(mix(base, hov, self.hover), act, self.active)
                sdf.fill_keep(face)
                let edge0 = mix(#x2D313B, #xDCE0E8, self.light)
                let acc = mix(#x0A84FF, #x007AFF, self.light)
                sdf.stroke(mix(edge0, acc, max(self.focus, self.active)), 0.75)
                let x = self.rect_size.x - 10.5
                let y = self.rect_size.y * 0.5
                sdf.move_to(x - 2.8, y - 1.2)
                sdf.line_to(x, y + 1.5)
                sdf.line_to(x + 2.8, y - 1.2)
                sdf.stroke(mix(#xB8C0CE, #x4B525E, self.light), 1.1)
                return sdf.result
            }
        }
        draw_text +: {
            light: mod.widgets.ux.LIGHT
            text_style: mod.widgets.ux.FONT_MEDIUM{font_size: 11.4}
            get_color: fn() {
                return mix(#xE5E9F0, #x1C222B, self.light)
            }
        }
    }

    mod.widgets.RibbonBtn = mod.widgets.nx.NxBtn{
        width: Fit height: 27 min_height: 27
        margin: 0.0
        spacing: 5.0
        align: Align{x: 0.5 y: 0.5}
        padding: Inset{left: 8 right: 9 top: 0 bottom: 0}
        icon_walk: Walk{width: 13.5 height: 13.5}
        draw_icon +: { color: #xC8CFD9 }
        draw_text +: {
            light: mod.widgets.ux.LIGHT
            text_style: mod.widgets.ux.FONT_MEDIUM{font_size: 11.4}
            get_color: fn() {
                let idle = mix(#xC4CBD6, #x4B5563, self.light)
                let active = mix(#x64B5FF, #x0066CC, self.light)
                let hov = mix(#xF3F4F6, #x111827, self.light)
                let c = mix(mix(idle, hov, self.hover * 0.8), active, self.on)
                return mix(c, mix(#x6E7480, #x9CA3AF, self.light), self.disabled)
            }
        }
        draw_bg +: {
            light: mod.widgets.ux.LIGHT
            pixel: fn() {
                let sdf = Sdf2d.viewport(self.pos * self.rect_size)
                sdf.box(0.5, 0.5, self.rect_size.x - 1.0, self.rect_size.y - 1.0, 6.0)
                let clear = vec4(0.0, 0.0, 0.0, 0.0)
                let hov = mix(#x2A2E37, #xECEFF5, self.light)
                let act = mix(#x19314A, #xE2EEFF, self.light)
                let dn = mix(#x213E5E, #xD4E5FA, self.light)
                let idle = mix(mix(clear, hov, self.hover * (1.0 - self.disabled)), act, self.on)
                sdf.fill_keep(mix(idle, dn, self.down * (1.0 - self.disabled)))
                let acc = mix(#x0A84FF, #x007AFF, self.light)
                let edge = mix(clear, acc, max(self.on * 0.25, self.focus * 0.8))
                sdf.stroke(edge, 0.75)
                return sdf.result
            }
        }
    }

    mod.widgets.RibbonPrimary = mod.widgets.nx.NxBtn{
        width: Fit height: 28 min_height: 28
        margin: 0.0
        spacing: 5.0
        align: Align{x: 0.5 y: 0.5}
        padding: Inset{left: 10 right: 11 top: 0 bottom: 0}
        icon_walk: Walk{width: 14 height: 14}
        draw_icon +: { color: #xFFFFFF }
        draw_text +: {
            light: mod.widgets.ux.LIGHT
            text_style: mod.widgets.ux.FONT_MEDIUM{font_size: 11.5}
            get_color: fn() {
                return mix(#xFFFFFF, mix(#x7E8490, #x8E8E93, self.light), self.disabled)
            }
        }
        draw_bg +: {
            light: mod.widgets.ux.LIGHT
            on_air: instance(0.0)
            pulse: instance(0.0)
            pixel: fn() {
                let sdf = Sdf2d.viewport(self.pos * self.rect_size)
                sdf.box(0.5, 0.5, self.rect_size.x - 1.0, self.rect_size.y - 1.0, 4.0)
                let base = mix(#x0A84FF, #x007AFF, self.light)
                let press = mix(#x0066CC, #x0055B8, self.light)
                let normal_fill = mix(mix(base, press, self.hover * 0.35), press, self.down)
                let p = 0.28 + 0.72 * self.pulse
                let air_fill = mix(mix(#x7F1D1D, #xDC2626, p), mix(#xB91C1C, #xEF4444, p), self.light)
                let fill = mix(normal_fill, air_fill, self.on_air)
                let dis = mix(#x2A2D34, #xD1D1D6, self.light)
                sdf.fill_keep(mix(fill, dis, self.disabled))
                let edge_norm = mix(vec4(0.0, 0.0, 0.0, 0.0), #x64B5FF, self.focus)
                let edge_air = mix(#xF87171, #xFF6B6B, self.pulse)
                sdf.stroke(mix(edge_norm, edge_air, self.on_air), 1.2)
                return sdf.result
            }
        }
    }
}
