//! Shared controls for the Studio project pages.
use dorobot_studio_plugin::*;

script_mod! {
    use mod.prelude.widgets.*
    use mod.widgets.*
    mod.widgets.AisleChoice = DropDownFlat{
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
            pixel: fn() {
                let sdf = Sdf2d.viewport(self.pos * self.rect_size)
                sdf.box(0.5, 0.5, self.rect_size.x - 1.0, self.rect_size.y - 1.0, 5.0)
                let base = mix(#xFFFFFF, #xF3F5F8, self.disabled)
                let face = mix(base, #xF2F5FA, self.hover * (1.0 - self.disabled))
                let edge = mix(#xD1D1D6, #x0A84FF, max(self.focus, self.active) * (1.0 - self.disabled))
                sdf.fill_keep(face)
                sdf.stroke(edge, 1.0)
                let x = self.rect_size.x - 13.0
                let y = self.rect_size.y * 0.5
                sdf.move_to(x - 3.5, y - 1.6)
                sdf.line_to(x, y + 1.8)
                sdf.line_to(x + 3.5, y - 1.6)
                sdf.stroke(mix(#x555D6A, #xA0A6B0, self.disabled), 1.3)
                return sdf.result
            }
        }
        draw_text +: {
            color: #x232933
            color_hover: #x11161F
            color_focus: #x11161F
            color_down: #x11161F
            color_disabled: #x8A919C
            text_style: mod.widgets.ux.TEXT_BODY{}
        }
    }
}
