//! Application commands. One logical command per entry point: the menu
//! item, the toolbar button and the key binding all dispatch the same
//! action, so they cannot disagree.

use gpui_kit::{App, KeyBinding, Menu, MenuItem};

gpui_kit::actions!(
    isma,
    [
        NewText,
        NewBlueprint,
        Open,
        Save,
        SaveAs,
        SaveAll,
        Close,
        CloseAll,
        Exit,
        Cut,
        Copy,
        Paste,
        Verify,
        Run,
        StoreSettings,
        LoadSettings,
    ]
);

/// Registers the key bindings and the component key contexts. Bindings must
/// exist before `set_menus`, which bakes shortcuts into the menu items.
pub fn bind(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("ctrl-n", NewText, None),
        KeyBinding::new("ctrl-b", NewBlueprint, None),
        KeyBinding::new("ctrl-o", Open, None),
        KeyBinding::new("ctrl-s", Save, None),
        KeyBinding::new("ctrl-shift-s", SaveAs, None),
        KeyBinding::new("ctrl-w", Exit, None),
        KeyBinding::new("ctrl-x", Cut, None),
        KeyBinding::new("ctrl-c", Copy, None),
        KeyBinding::new("ctrl-v", Paste, None),
        KeyBinding::new("ctrl-f4", Verify, None),
        KeyBinding::new("ctrl-f5", Run, None),
    ]);
}

/// Builds the menu bar: File, Edit, Simulation (the reference's three
/// menus, with the reference's item order and separators).
pub fn set_menus(cx: &mut App) {
    cx.set_menus(app_menus());
    // gpui-component's AppMenuBar renders from the global state; cx.set_menus
    // alone only reaches the platform (accelerators and native bars).
    gpui_kit::base::GlobalState::global_mut(cx)
        .set_app_menus(app_menus().into_iter().map(Menu::owned).collect());
}

fn app_menus() -> Vec<Menu> {
    vec![
        Menu {
            name: "File".into(),
            disabled: false,
            items: vec![
                MenuItem::action("New Text", NewText),
                MenuItem::action("New Statechart", NewBlueprint),
                MenuItem::separator(),
                MenuItem::action("Open…", Open),
                MenuItem::action("Save", Save),
                MenuItem::action("Save as…", SaveAs),
                MenuItem::action("Save All", SaveAll),
                MenuItem::separator(),
                MenuItem::action("Close", Close),
                MenuItem::action("Close All", CloseAll),
                MenuItem::separator(),
                MenuItem::action("Exit", Exit),
            ],
        },
        Menu {
            name: "Edit".into(),
            disabled: false,
            items: vec![
                MenuItem::action("Cut", Cut),
                MenuItem::action("Copy", Copy),
                MenuItem::action("Paste", Paste),
            ],
        },
        Menu {
            name: "Simulation".into(),
            disabled: false,
            items: vec![
                MenuItem::action("Verify", Verify),
                MenuItem::action("Run", Run),
                MenuItem::separator(),
                MenuItem::action("Store Settings…", StoreSettings),
                MenuItem::action("Load Settings…", LoadSettings),
            ],
        },
    ]
}
