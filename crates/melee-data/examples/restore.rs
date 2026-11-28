//! Restores an NKit image to a checked RVZ, as the player does:
//! `cargo run -p melee-data --example restore -- NKIT OUT.rvz`. For checking locally; never
//! commit what it writes. It prints each stage's progress and how long each took.

use std::ops::ControlFlow;

use melee_data::nkit::Stage;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [nkit, out] = &args[..] else {
        eprintln!("usage: restore NKIT OUT.rvz");
        std::process::exit(2);
    };
    let start = std::time::Instant::now();
    let mut shown: Option<(Stage, u64)> = None;
    let mut stage_start = start;
    let result = melee_data::nkit::restore(nkit.as_ref(), out.as_ref(), |s| {
        let percent = s.done * 100 / s.of.max(1);
        match shown {
            Some((stage, p)) if stage == s.stage && percent < p + 10 => {}
            _ => {
                if shown.is_some_and(|(stage, _)| stage != s.stage) {
                    eprintln!(
                        "  writing took {:.1} s",
                        stage_start.elapsed().as_secs_f64()
                    );
                    stage_start = std::time::Instant::now();
                }
                shown = Some((s.stage, percent));
                eprintln!("{:?} {percent}%", s.stage);
            }
        }
        ControlFlow::Continue(())
    });
    match result {
        Ok(()) => eprintln!(
            "  checking took {:.1} s\nrestored to {out} in {:.1} s",
            stage_start.elapsed().as_secs_f64(),
            start.elapsed().as_secs_f64()
        ),
        Err(e) => {
            eprintln!("{nkit}: {e}");
            std::process::exit(1);
        }
    }
}
