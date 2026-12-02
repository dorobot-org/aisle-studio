//! Shared controls for the Studio project pages.
use dorobot_studio_plugin::*;

script_mod! {
    use mod.prelude.widgets.*
    use mod.widgets.*
    mod.widgets.AisleChoice = DropDown{
        popup_menu:PopupMenu{
            width:Fit{max:FitBound.Rel{base:Base.Full factor:0.94}}
            padding:4 draw_bg.border_radius:5.
            menu_item:PopupMenuItem{
                padding:Inset{left:16 right:14 top:5 bottom:5}
                draw_bg.border_radius:3.
            }
        }
    }
}
