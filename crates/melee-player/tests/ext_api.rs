//! Integration smoke test verifying `melee_player` can be consumed as a Rust library by a
//! downstream crate with custom [`Brand`], [`Extension`], and [`TickExtension`] implementations.

use melee_player::{
    Brand, Extension, GAME_STACK, HudContext, MenuAction, MenuIntercept, MenuPlace, NoopExtension,
    PanelContext, SnapshotError, TabSpec, TickContext, TickExtension, TickOutcome, brand, egui,
};

struct DemoTick {
    intercepts: usize,
}

impl TickExtension for DemoTick {
    fn on_menu_action(&mut self, place: MenuPlace, action: MenuAction) -> MenuIntercept {
        if place == MenuPlace::Options && action.confirm && action.hovered_selection == 2 {
            self.intercepts += 1;
            MenuIntercept::OpenSettings
        } else {
            MenuIntercept::Pass
        }
    }

    fn step(&mut self, ctx: &mut TickContext<'_>) -> TickOutcome {
        TickOutcome::Run(ctx.pads())
    }
}

struct DemoExt {
    tabs: [TabSpec; 1],
    hud_calls: usize,
}

impl Extension for DemoExt {
    fn take_tick_extension(&mut self) -> Option<Box<dyn TickExtension>> {
        Some(Box::new(DemoTick { intercepts: 0 }))
    }

    fn wants_hud(&self) -> bool {
        true
    }

    fn hud_takes_pad(&self) -> bool {
        false
    }

    fn paint_hud(&mut self, ctx: &egui::Context, hud: &mut HudContext<'_>) {
        self.hud_calls += 1;
        let _ = (ctx, hud.menu_place, hud.aspect, hud.tick);
    }

    fn extra_tabs(&self) -> &[TabSpec] {
        &self.tabs
    }

    fn show_tab(&mut self, ui: &mut egui::Ui, tab_id: &str, ctx: &mut PanelContext<'_>) {
        if tab_id == "online" {
            ui.label("Online settings");
            ctx.set_message("connected", true);
        }
    }

    fn online_locked(&self) -> bool {
        true
    }
}

#[test]
fn library_extension_surface_compiles_and_exposes_defaults() {
    assert_eq!(GAME_STACK, 512 << 20);
    let default_brand = Brand::melee_hd();
    assert_eq!(default_brand.name, "melee-hd");
    assert_eq!(default_brand.version, env!("CARGO_PKG_VERSION"));
    assert_eq!(default_brand.settings_dir, "melee-hd");
    assert_eq!(default_brand.dev_settings_dir, "melee-hd-dev");
    assert_eq!(default_brand.settings_env_var, "MELEE_HD_SETTINGS");
    assert_eq!(default_brand.allow_update_check, None);
    assert!(default_brand.default_deflicker);
    assert_eq!(brand(), &default_brand);

    let custom_brand = Brand {
        name: "demo-client".to_owned(),
        version: "0.1.0".to_owned(),
        settings_dir: "demo-client".to_owned(),
        dev_settings_dir: "demo-client-dev".to_owned(),
        settings_env_var: "DEMO_CLIENT_SETTINGS".to_owned(),
        repository_url: "https://github.com/example/demo-client".to_owned(),
        log_stem: "demo-client".to_owned(),
        allow_update_check: Some(true),
        default_deflicker: false,
    };
    assert!(!custom_brand.default_deflicker);
    assert_eq!(custom_brand.allow_update_check, Some(true));

    let mut noop = NoopExtension;
    assert!(noop.take_tick_extension().is_none());
    assert!(!noop.wants_hud());
    assert!(!noop.hud_takes_pad());
    assert!(noop.extra_tabs().is_empty());
    assert!(!noop.online_locked());

    let mut ext = DemoExt {
        tabs: [TabSpec {
            id: "online",
            title: "Online",
        }],
        hud_calls: 0,
    };
    assert!(ext.wants_hud());
    assert!(!ext.hud_takes_pad());
    assert!(ext.online_locked());
    assert_eq!(ext.extra_tabs().len(), 1);
    let mut tick_ext = ext.take_tick_extension().expect("tick extension");
    assert!(!tick_ext.drives_rollback());
    let deflicker_press = MenuAction {
        port: 0,
        confirm: true,
        back: false,
        z: false,
        hovered_selection: 2,
    };
    assert_eq!(
        tick_ext.on_menu_action(MenuPlace::Options, deflicker_press),
        MenuIntercept::OpenSettings
    );
    assert_eq!(
        tick_ext.on_menu_action(MenuPlace::Main, deflicker_press),
        MenuIntercept::Pass
    );

    // Ensure rollback replay & error types remain publicly callable from downstream crates.
    let _check_rollback_api = |ctx: &mut TickContext<'_>| -> Result<(), SnapshotError> {
        let mut snap = ctx.save_snapshot();
        ctx.save_snapshot_into(&mut snap);
        ctx.restore_snapshot(&snap)?;
        let _ = ctx.step_replay_silent(ctx.pads())?;
        let _ = ctx.step_replay_present(ctx.pads())?;
        Ok(())
    };
    let _ = _check_rollback_api;
    assert_ne!(
        SnapshotError::SessionKindMismatch,
        SnapshotError::SceneBoundaryCrossed
    );
    assert_ne!(
        SnapshotError::LegacyRecorderActive,
        SnapshotError::SceneBoundaryCrossed
    );

    // Ensure the top-level `run` entrypoint signature accepts `Brand` and `Box<dyn Extension>`.
    let _entry: fn(Brand, Box<dyn Extension>) -> std::process::ExitCode = melee_player::run;
}
