//! A replay's first frames drawn ahead ([`crate::ahead`]): the renderer that then shows them
//! makes none of their pipelines at its draws, and draws the frames a renderer that drew nothing
//! ahead draws. Skips without the disc or a hardware GPU.

use crate::{Session, gpu_for};

/// A renderer at the console's size, its frames read back, with no list: every pipeline its
/// draws need is made at the draw unless another renderer made it.
fn renderer(gpu: &crate::present::Gpu) -> melee_gpu::Renderer {
    let mut r = gpu.renderer(1, 1, crate::present::Aspect::GAME);
    r.xfb_readback = true;
    r
}

#[test]
fn the_first_frames_drawn_ahead_find_their_pipelines_made() {
    crate::on_game_stack(|| {
        let Ok(disc) = std::env::var("SSBM_DISC") else {
            melee_local_data::skip!("skipped: no disc");
            return;
        };
        let Some(gpu) = crate::present::Gpu::for_tests() else {
            eprintln!("skipped: no hardware GPU");
            return;
        };
        let mut args = crate::parse_args_from(Vec::new()).expect("the defaults");
        args.disc = disc;
        args.mute = true;
        args.replay = Some(std::path::PathBuf::from(crate::predict_tests::REPLAY));
        // A command line's replay, as `--replay` runs it: not the front end's power-on.
        args.front = false;
        args.power_on = false;
        let ticks = 20;
        // `gpu`'s shared pipelines are its own: none another test made.
        assert!(gpu.specialized.is_empty());
        let mut s = Session::start(&args).expect("the replay's match");
        let seeded = s.clone_match_muted().expect("muted match clone");
        assert!(std::sync::Arc::ptr_eq(&s.dol, &seeded.dol));
        assert!(std::sync::Arc::ptr_eq(
            s.replay.as_ref().expect("replay"),
            seeded.replay.as_ref().expect("seeded replay"),
        ));
        assert!(seeded.sound.is_none() && seeded.game().audio.mix.is_none());
        let ahead = crate::ahead::start(
            renderer(&gpu),
            gpu.renderer(1, 1, crate::present::Aspect::GAME),
            &args,
            Some(seeded),
            (false, true),
            (ticks, ticks, false),
        );
        let own = loop {
            match ahead.take() {
                crate::ahead::Take::Ready(r) => break *r,
                crate::ahead::Take::Waiting => {}
                crate::ahead::Take::Failed => panic!("draw-ahead thread failed"),
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        };
        ahead.join();
        assert!(!gpu.specialized.is_empty(), "nothing drawn ahead");
        let mut own = gpu_for(own, false, true);
        let mut plain = gpu_for(
            {
                let mut r = renderer(&gpu);
                r.share_specialized(None);
                r
            },
            false,
            true,
        );
        let new = || {
            let mut f = melee_render::frame::Frames::new();
            f.space.load_dol(&s.dol);
            f
        };
        let (mut frames, mut plain_frames) = (new(), new());
        let rest = [melee_sim::input::pad::PadStatus::default(); 4];
        for tick in 0..ticks {
            let f = s.tick(rest);
            if !f.draws.is_empty() {
                let (game, data) = (s.game(), s.data());
                let a = own.draw(&mut frames, game, data, &f.draws, None);
                let b = plain.draw(&mut plain_frames, game, data, &f.draws, None);
                assert!(
                    a.last().map(|i| &i.rgba) == b.last().map(|i| &i.rgba),
                    "tick {tick}: the frame drawn after drawing ahead"
                );
            }
            s.recycle(f);
        }
        let (own, plain) = (own.into_renderer(), plain.into_renderer());
        let (o, p) = (own.specialized_stats(), plain.specialized_stats());
        // The frames need pipelines: the plain renderer made them, some at its draws (how many
        // there rather than on its threads depends on the machine's load).
        assert!(
            p.made > 10 && p.on_the_spot > 0,
            "the frames needed {} ({} at the draws)",
            p.made,
            p.on_the_spot
        );
        assert_eq!(
            o.on_the_spot, 0,
            "pipelines made at the draws after drawing ahead ({} taken)",
            o.shared
        );
    });
}
