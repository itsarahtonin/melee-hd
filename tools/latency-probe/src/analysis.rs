// SPDX-License-Identifier: GPL-3.0-or-later

//! What a run measured, read back from its folder and joined: the probe's presses and the
//! screen's answers (`presses.csv`), the player's own account of each key event
//! (`latency.probe.csv`, `--probe-flash`'s) and of each tick (`latency.csv`, the latency log),
//! and PresentMon's of each present (`presentmon.csv`, when it ran). All times are milliseconds
//! on the performance counter, which both processes read.

use std::fmt::Write as _;
use std::path::Path;

/// The square's level above which it's white, and below which it's black (0 to 1).
pub const WHITE: f32 = 0.75;
pub const BLACK: f32 = 0.25;

/// A desktop image the screen showed: when it was presented (the duplication's
/// `LastPresentTime`), when the probe had it, and the square's level there.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Sample {
    pub present_ms: f64,
    pub acquired_ms: f64,
    pub level: f32,
}

impl Sample {
    /// Whether this image answers a press (`down`, the square white) or a release (black).
    pub fn answers(&self, down: bool) -> bool {
        if down {
            self.level > WHITE
        } else {
            self.level < BLACK
        }
    }
}

/// The first image presented after `sent_ms` that answers the key event (`down` a press).
pub fn first_answer(samples: &[Sample], sent_ms: f64, down: bool) -> Option<Sample> {
    samples
        .iter()
        .find(|s| s.present_ms > sent_ms && s.answers(down))
        .copied()
}

/// A key event the probe sent, and the image that answered it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Press {
    pub down: bool,
    pub sent_ms: f64,
    pub seen: Option<Sample>,
}

/// A key event as the player saw it (`latency.probe.csv`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct KeyEvent {
    pub down: bool,
    /// When the event loop handed it over.
    pub key_ms: f64,
    /// The tick that read it, and the tick it reached (with the added delay).
    pub read_tick: usize,
    pub tick: usize,
    /// When the present call of the first frame that showed it returned, and its number.
    pub presented_ms: f64,
    pub present: u64,
}

/// A tick's row of the latency log.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Row {
    pub time_ms: f64,
    pub presented_ms: Option<f64>,
    pub shown_ms: Option<f64>,
    pub measured: Option<bool>,
}

/// A present as PresentMon saw it: when the present call started and how long it took, and
/// how long from its start until the frame was displayed.
#[derive(Clone, Debug, PartialEq)]
pub struct PmPresent {
    pub start_ms: f64,
    pub in_present_ms: f64,
    pub until_displayed_ms: Option<f64>,
    pub mode: String,
}

/// One key event's measures, milliseconds from the probe's `SendInput`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Measure {
    pub down: bool,
    /// To the screen showing the answer, by the desktop duplication.
    pub probe: Option<f64>,
    /// To the player's event loop having the key.
    pub delivered: Option<f64>,
    /// From the event loop having it to the tick that read it starting.
    pub wait: Option<f64>,
    /// From the tick that read it to the tick it reached (the added delay).
    pub held: Option<f64>,
    /// The reached tick's start to its frame's present call returning, and to the frame shown
    /// (the latency log's `presented_ms` and `shown_ms`), and whether that was measured.
    pub tick_presented: Option<f64>,
    pub tick_shown: Option<f64>,
    pub measured: Option<bool>,
    /// To the frame shown, by the player's own account (the sum of the above).
    pub player: Option<f64>,
    /// To the frame shown, by PresentMon.
    pub presentmon: Option<f64>,
    pub pm_mode: Option<String>,
}

/// Reads a CSV's rows as maps from its header's names.
fn csv(text: &str) -> (Vec<String>, Vec<Vec<String>>) {
    let mut lines = text.lines().filter(|l| !l.trim().is_empty());
    let header: Vec<String> = lines
        .next()
        .unwrap_or_default()
        .split(',')
        .map(|s| s.trim().to_owned())
        .collect();
    let rows = lines
        .map(|l| l.split(',').map(|s| s.trim().to_owned()).collect())
        .collect();
    (header, rows)
}

fn column(header: &[String], name: &str) -> Result<usize, String> {
    header
        .iter()
        .position(|h| h == name)
        .ok_or_else(|| format!("no column {name}"))
}

fn num(v: Option<&String>) -> Option<f64> {
    v.and_then(|s| s.parse().ok())
}

pub fn parse_presses(text: &str) -> Result<Vec<Press>, String> {
    let (h, rows) = csv(text);
    let (down, sent, seen, acquired, level) = (
        column(&h, "event")?,
        column(&h, "sent_ms")?,
        column(&h, "seen_ms")?,
        column(&h, "acquired_ms")?,
        column(&h, "level")?,
    );
    Ok(rows
        .iter()
        .filter_map(|r| {
            let sent_ms = num(r.get(sent))?;
            let seen = match (num(r.get(seen)), num(r.get(acquired)), num(r.get(level))) {
                (Some(present_ms), Some(acquired_ms), Some(level)) => Some(Sample {
                    present_ms,
                    acquired_ms,
                    level: level as f32,
                }),
                _ => None,
            };
            Some(Press {
                down: r.get(down)? == "down",
                sent_ms,
                seen,
            })
        })
        .collect())
}

pub fn presses_csv(presses: &[Press]) -> String {
    let mut s = String::from("event,sent_ms,seen_ms,acquired_ms,level\n");
    for p in presses {
        let (seen, acquired, level) =
            p.seen
                .map_or((String::new(), String::new(), String::new()), |v| {
                    (
                        format!("{:.4}", v.present_ms),
                        format!("{:.4}", v.acquired_ms),
                        format!("{:.3}", v.level),
                    )
                });
        let _ = writeln!(
            s,
            "{},{:.4},{seen},{acquired},{level}",
            if p.down { "down" } else { "up" },
            p.sent_ms
        );
    }
    s
}

pub fn parse_events(text: &str) -> Result<Vec<KeyEvent>, String> {
    let (h, rows) = csv(text);
    let c = |n| column(&h, n);
    let (event, key, read, tick, presented, present) = (
        c("event")?,
        c("key_ms")?,
        c("read_tick")?,
        c("tick")?,
        c("presented_ms")?,
        c("present")?,
    );
    Ok(rows
        .iter()
        .filter_map(|r| {
            Some(KeyEvent {
                down: r.get(event)? == "down",
                key_ms: num(r.get(key))?,
                read_tick: r.get(read)?.parse().ok()?,
                tick: r.get(tick)?.parse().ok()?,
                presented_ms: num(r.get(presented))?,
                present: r.get(present)?.parse().ok()?,
            })
        })
        .collect())
}

/// The latency log's rows, by tick (its `tick` column counts its rows).
pub fn parse_log(text: &str) -> Result<Vec<Row>, String> {
    let (h, rows) = csv(text);
    let c = |n| column(&h, n);
    let (tick, time, presented, shown, measured) = (
        c("tick")?,
        c("time_ms")?,
        c("presented_ms")?,
        c("shown_ms")?,
        c("shown_measured")?,
    );
    let mut out = Vec::with_capacity(rows.len());
    for r in &rows {
        let t: usize = r
            .get(tick)
            .and_then(|s| s.parse().ok())
            .ok_or("a row without its tick")?;
        if t != out.len() {
            return Err(format!("the log's row {} is tick {t}", out.len()));
        }
        out.push(Row {
            time_ms: num(r.get(time)).ok_or("a row without its time")?,
            presented_ms: num(r.get(presented)),
            shown_ms: num(r.get(shown)),
            measured: r.get(measured).and_then(|s| match s.as_str() {
                "1" => Some(true),
                "0" => Some(false),
                _ => None,
            }),
        });
    }
    Ok(out)
}

/// PresentMon's CSV, run with `--qpc_time_ms` (its frames' CPU start in milliseconds on the
/// performance counter: 2.6's `CPUStartQPCTimeInMs`), else `--qpc_time` (counts, at `freq` a
/// second). PresentMon 2's CPU start is when the CPU started the frame (the last present's
/// return): the present call starts `MsCPUBusy` later, and `MsUntilDisplayed` counts from there.
pub fn parse_presentmon(text: &str, freq: f64) -> Result<Vec<PmPresent>, String> {
    let (h, rows) = csv(text);
    let (start, scale) = if let Ok(c) = column(&h, "CPUStartQPCTimeInMs") {
        (c, 1.0)
    } else if let Ok(c) = column(&h, "CPUStartQPC") {
        (c, 1000.0 / freq)
    } else {
        return Err(
            "no CPUStartQPC or CPUStartQPCTimeInMs column: run PresentMon with --qpc_time_ms"
                .into(),
        );
    };
    let (in_present, until, busy, mode) = (
        column(&h, "MsInPresentAPI")?,
        column(&h, "MsUntilDisplayed")?,
        column(&h, "MsCPUBusy").ok(),
        column(&h, "PresentMode").ok(),
    );
    Ok(rows
        .iter()
        .filter_map(|r| {
            let busy = busy.and_then(|b| num(r.get(b))).unwrap_or(0.0);
            Some(PmPresent {
                start_ms: num(r.get(start))? * scale + busy,
                in_present_ms: num(r.get(in_present))?,
                until_displayed_ms: num(r.get(until)),
                mode: mode.and_then(|m| r.get(m)).cloned().unwrap_or_default(),
            })
        })
        .collect())
}

/// The present PresentMon saw whose call returned at `returned_ms` (within a millisecond).
fn pm_present(pm: &[PmPresent], returned_ms: f64) -> Option<&PmPresent> {
    pm.iter()
        .map(|p| (p, (p.start_ms + p.in_present_ms - returned_ms).abs()))
        .filter(|(_, d)| *d < 1.0)
        .min_by(|a, b| a.1.total_cmp(&b.1))
        .map(|(p, _)| p)
}

/// Each press's measures: the player's event for it is the next of its kind the event loop had
/// after it was sent (within 250 ms, and before the next was sent), and that event's frame is the latency log's row for the
/// tick it reached (the row's frame is the first drawn after its tick, the frame that showed it).
pub fn join(presses: &[Press], events: &[KeyEvent], log: &[Row], pm: &[PmPresent]) -> Vec<Measure> {
    let mut next = 0;
    presses
        .iter()
        .enumerate()
        .map(|(i, p)| {
            let mut m = Measure {
                down: p.down,
                probe: p.seen.map(|s| s.present_ms - p.sent_ms),
                ..Measure::default()
            };
            // Before the next key event was sent: the probe sends one only after the last's
            // answer, or its wait, ended.
            let before = presses.get(i + 1).map_or(f64::INFINITY, |q| q.sent_ms);
            let found = events[next..].iter().position(|e| {
                e.down == p.down
                    && e.key_ms >= p.sent_ms - 0.5
                    && e.key_ms <= (p.sent_ms + 250.0).min(before)
            });
            let Some(at) = found else {
                return m;
            };
            let e = events[next + at];
            next += at + 1;
            m.delivered = Some(e.key_ms - p.sent_ms);
            if let Some(q) = pm_present(pm, e.presented_ms) {
                m.presentmon = q.until_displayed_ms.map(|u| q.start_ms + u - p.sent_ms);
                m.pm_mode = Some(q.mode.clone());
            }
            let (Some(row), Some(read)) = (log.get(e.tick), log.get(e.read_tick)) else {
                return m;
            };
            let Some(presented) = row.presented_ms else {
                return m;
            };
            // The reached tick's start, on the counter, from its frame's present.
            let start = e.presented_ms - presented;
            let read_start = start - (row.time_ms - read.time_ms);
            m.wait = Some(read_start - e.key_ms);
            m.held = Some(start - read_start);
            m.tick_presented = Some(presented);
            m.tick_shown = row.shown_ms;
            m.measured = row.measured;
            m.player = row.shown_ms.map(|s| start + s - p.sent_ms);
            m
        })
        .collect()
}

/// Median, mean, 99th percentile and extremes of `v`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Dist {
    pub n: usize,
    pub min: f64,
    pub median: f64,
    pub mean: f64,
    pub p99: f64,
    pub max: f64,
}

impl Dist {
    pub fn of(mut v: Vec<f64>) -> Option<Dist> {
        if v.is_empty() {
            return None;
        }
        v.sort_by(f64::total_cmp);
        let n = v.len();
        let at = |q: f64| v[((q * (n - 1) as f64).round() as usize).min(n - 1)];
        Some(Dist {
            n,
            min: v[0],
            median: if n % 2 == 1 {
                v[n / 2]
            } else {
                (v[n / 2 - 1] + v[n / 2]) / 2.0
            },
            mean: v.iter().sum::<f64>() / n as f64,
            p99: at(0.99),
            max: v[n - 1],
        })
    }
}

impl std::fmt::Display for Dist {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{:>4}  {:>7.2}  {:>7.2}  {:>7.2}  {:>7.2}  {:>7.2}",
            self.n, self.min, self.median, self.mean, self.p99, self.max
        )
    }
}

pub fn measures_csv(ms: &[Measure]) -> String {
    let o = |v: Option<f64>| v.map_or(String::new(), |v| format!("{v:.3}"));
    let mut s = String::from(
        "event,probe_ms,delivered_ms,wait_ms,held_ms,tick_presented_ms,tick_shown_ms,shown_measured,player_ms,presentmon_ms,pm_mode\n",
    );
    for m in ms {
        let _ = writeln!(
            s,
            "{},{},{},{},{},{},{},{},{},{},{}",
            if m.down { "down" } else { "up" },
            o(m.probe),
            o(m.delivered),
            o(m.wait),
            o(m.held),
            o(m.tick_presented),
            o(m.tick_shown),
            m.measured
                .map_or(String::new(), |b| u8::from(b).to_string()),
            o(m.player),
            o(m.presentmon),
            m.pm_mode.clone().unwrap_or_default(),
        );
    }
    s
}

/// The run's report: each measure's distribution over the key events.
pub fn report(ms: &[Measure]) -> String {
    let mut s = String::new();
    let sent = ms.len();
    let answered = ms.iter().filter(|m| m.probe.is_some()).count();
    let joined = ms.iter().filter(|m| m.player.is_some()).count();
    let measured = ms.iter().filter(|m| m.measured == Some(true)).count();
    let _ = writeln!(
        s,
        "{sent} key events ({} presses), {answered} answered on screen, {joined} found in the player's log ({measured} with shown_ms measured)",
        ms.iter().filter(|m| m.down).count()
    );
    let _ = writeln!(
        s,
        "milliseconds                                 n      min   median     mean     p99      max"
    );
    let mut line = |what: &str, f: &dyn Fn(&Measure) -> Option<f64>| {
        if let Some(d) = Dist::of(ms.iter().filter_map(f).collect()) {
            let _ = writeln!(s, "  {what:<40} {d}");
        }
    };
    line("press to screen (probe)", &|m| m.probe);
    line("  presses only", &|m| m.probe.filter(|_| m.down));
    line("  releases only", &|m| m.probe.filter(|_| !m.down));
    line("press to shown (player's log)", &|m| m.player);
    line("press to displayed (PresentMon)", &|m| m.presentmon);
    line("  SendInput to the event loop", &|m| m.delivered);
    line("  event loop to the tick's read", &|m| m.wait);
    line("  the added delay", &|m| m.held);
    line("  tick start to presented (log)", &|m| m.tick_presented);
    line("  tick start to shown (log)", &|m| m.tick_shown);
    line("probe less player's log", &|m| Some(m.probe? - m.player?));
    line("probe less PresentMon", &|m| Some(m.probe? - m.presentmon?));
    line("PresentMon less player's log", &|m| {
        Some(m.presentmon? - m.player?)
    });
    let mut modes: Vec<(String, usize)> = Vec::new();
    for m in ms.iter().filter_map(|m| m.pm_mode.as_ref()) {
        match modes.iter_mut().find(|(k, _)| k == m) {
            Some((_, n)) => *n += 1,
            None => modes.push((m.clone(), 1)),
        }
    }
    for (mode, n) in modes {
        let _ = writeln!(s, "  PresentMon's present mode: {mode} ({n})");
    }
    s
}

/// A run's folder read back and joined: the measures and the report.
pub fn analyze(dir: &Path) -> Result<(Vec<Measure>, String), String> {
    let read = |name: &str| {
        std::fs::read_to_string(dir.join(name))
            .map_err(|e| format!("{}: {e}", dir.join(name).display()))
    };
    let presses = parse_presses(&read("presses.csv")?)?;
    let events = read("latency.probe.csv").map_or_else(
        |e| {
            eprintln!("{e}: the player's events left out");
            Ok(Vec::new())
        },
        |t| parse_events(&t),
    )?;
    let log = read("latency.csv").map_or_else(
        |e| {
            eprintln!("{e}: the latency log left out");
            Ok(Vec::new())
        },
        |t| parse_log(&t),
    )?;
    let pm = match read("presentmon.csv") {
        Ok(t) => {
            let freq = read("clock.txt")
                .ok()
                .and_then(|t| t.trim().parse().ok())
                .unwrap_or(10_000_000.0);
            parse_presentmon(&t, freq).unwrap_or_else(|e| {
                eprintln!("presentmon.csv: {e}");
                Vec::new()
            })
        }
        Err(_) => Vec::new(),
    };
    let ms = join(&presses, &events, &log, &pm);
    Ok((ms.clone(), report(&ms)))
}

/// Two runs' medians compared: the second's press to screen less the first's (the self-test,
/// `--added-delay 2` against none, should come out 33.4 ms: two ticks of 16.683).
pub fn compare(a: &[Measure], b: &[Measure]) -> String {
    let med = |ms: &[Measure], f: &dyn Fn(&Measure) -> Option<f64>| {
        Dist::of(ms.iter().filter_map(f).collect()).map(|d| d.median)
    };
    let mut s = String::new();
    for (what, f) in [
        (
            "press to screen (probe)",
            &(|m: &Measure| m.probe) as &dyn Fn(&Measure) -> Option<f64>,
        ),
        ("press to shown (player's log)", &|m: &Measure| m.player),
        ("the added delay", &|m: &Measure| m.held),
    ] {
        if let (Some(x), Some(y)) = (med(a, f), med(b, f)) {
            let _ = writeln!(s, "  {what}: median {x:.2} then {y:.2}, {:+.2} ms", y - x);
        }
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(present_ms: f64, level: f32) -> Sample {
        Sample {
            present_ms,
            acquired_ms: present_ms + 0.4,
            level,
        }
    }

    /// The answer is the first image presented after the key was sent at the level it asks
    /// for: not one presented before it (even if had later), and not a level between.
    #[test]
    fn the_answer_is_the_first_image_after_the_press_at_its_level() {
        let samples = [
            sample(99.0, 1.0),
            sample(101.0, 0.0),
            sample(105.0, 0.5),
            sample(109.0, 0.98),
            sample(113.0, 1.0),
            sample(117.0, 0.1),
        ];
        assert_eq!(first_answer(&samples, 100.0, true), Some(samples[3]));
        assert_eq!(first_answer(&samples, 110.0, false), Some(samples[5]));
        assert_eq!(first_answer(&samples, 100.0, false), Some(samples[1]));
        assert_eq!(first_answer(&samples, 117.0, true), None);
    }

    fn press(down: bool, sent_ms: f64, seen: f64) -> Press {
        Press {
            down,
            sent_ms,
            seen: Some(sample(seen, if down { 1.0 } else { 0.0 })),
        }
    }

    fn event(
        down: bool,
        key_ms: f64,
        read_tick: usize,
        tick: usize,
        presented_ms: f64,
    ) -> KeyEvent {
        KeyEvent {
            down,
            key_ms,
            read_tick,
            tick,
            presented_ms,
            present: 0,
        }
    }

    /// Ticks every 16.683 ms from 1000, each frame presented 5 ms after its tick's start and
    /// shown 3 ms after that.
    fn log(n: usize) -> Vec<Row> {
        (0..n)
            .map(|t| Row {
                time_ms: t as f64 * 16.683,
                presented_ms: Some(5.0),
                shown_ms: Some(8.0),
                measured: Some(t % 2 == 0),
            })
            .collect()
    }

    /// Each press finds the player's event of its kind after it, the log's row of the tick it
    /// reached, and the parts add up to the player's own press to shown; a press the player
    /// never had (a lost event) takes none, and the next press still finds its own.
    #[test]
    fn presses_join_their_events_and_ticks() {
        let tick = |t: usize| 1000.0 + t as f64 * 16.683;
        let presses = [
            press(true, 1001.0, 1030.0),
            press(false, 1060.0, 1110.0),
            press(true, 1200.0, 1250.0),
            press(true, 1300.0, 1350.0),
        ];
        let events = [
            // Delivered 0.5 ms after its press, read by tick 1, reached tick 3 (delay 2).
            event(true, 1001.5, 1, 3, tick(3) + 5.0),
            event(false, 1060.2, 4, 6, tick(6) + 5.0),
            // The third press's event never came; the fourth's did.
            event(true, 1300.3, 18, 20, tick(20) + 5.0),
        ];
        let ms = join(&presses, &events, &log(30), &[]);
        let close = |a: Option<f64>, b: f64| (a.expect("a value") - b).abs() < 1e-6;
        let m = &ms[0];
        assert!(close(m.probe, 29.0) && close(m.delivered, 0.5));
        assert!(close(m.wait, tick(1) - 1001.5) && close(m.held, 2.0 * 16.683));
        assert!(close(m.tick_presented, 5.0) && close(m.tick_shown, 8.0));
        assert!(close(m.player, tick(3) + 8.0 - 1001.0));
        assert_eq!(m.measured, Some(false));
        assert!(close(ms[1].player, tick(6) + 8.0 - 1060.0) && !ms[1].down);
        assert_eq!(ms[2].delivered, None);
        assert_eq!(ms[2].player, None);
        assert!(close(ms[2].probe, 50.0));
        assert!(close(ms[3].player, tick(20) + 8.0 - 1300.0));
        let report = report(&ms);
        assert!(report.starts_with("4 key events (3 presses), 4 answered on screen, 3 found"));
    }

    /// PresentMon's present is the one whose call returned when the flash's frame's did.
    #[test]
    fn presentmon_joins_by_the_present_call() {
        let csv = "\u{feff}Application,ProcessID,PresentMode,MsInPresentAPI,MsUntilDisplayed,CPUStartQPCTimeInMs,MsCPUBusy\n\
                   melee-hd.exe,1,Hardware: Independent Flip,0.400,4.000,1029.000,6.000\n\
                   melee-hd.exe,1,Hardware: Independent Flip,0.500,NA,1034.000,6.000\n";
        let pm = parse_presentmon(csv, 1.0).expect("parsed");
        assert_eq!(pm.len(), 2);
        let presses = [press(true, 1000.0, 1041.0)];
        let events = [event(true, 1000.5, 0, 0, 1035.4)];
        let ms = join(&presses, &events, &[], &pm);
        assert!((ms[0].presentmon.unwrap() - 39.0).abs() < 1e-9);
        assert_eq!(ms[0].pm_mode.as_deref(), Some("Hardware: Independent Flip"));
        // Off by more than a millisecond: no present.
        let events = [event(true, 1000.5, 0, 0, 1037.0)];
        assert_eq!(join(&presses, &events, &[], &pm)[0].pm_mode, None);
        // Counts at 10 MHz.
        let csv = "CPUStartQPC,MsInPresentAPI,MsUntilDisplayed\n10350000,0.4,4.0\n";
        assert_eq!(parse_presentmon(csv, 1e7).unwrap()[0].start_ms, 1035.0);
    }

    #[test]
    fn files_read_back() {
        let presses = [
            press(true, 1.5, 20.25),
            Press {
                down: false,
                sent_ms: 40.0,
                seen: None,
            },
        ];
        assert_eq!(parse_presses(&presses_csv(&presses)).unwrap(), presses);
        let events = parse_events(
            "event,key_ms,read_tick,tick,presented_ms,present\ndown,10.5,3,5,60.25,41\n",
        )
        .unwrap();
        assert_eq!(
            events,
            [event(true, 10.5, 3, 5, 60.25)].map(|e| KeyEvent { present: 41, ..e })
        );
        let header = "tick,time_ms,late_ms,presented_ms,shown_ms,shown_measured";
        let rows = parse_log(&format!(
            "{header}\n0,0.000,0.1,4.0,7.5,1\n1,16.683,0.1,,,\n"
        ))
        .unwrap();
        assert_eq!(rows[0].shown_ms, Some(7.5));
        assert_eq!(rows[0].measured, Some(true));
        assert_eq!(rows[1].presented_ms, None);
        assert!(parse_log(&format!("{header}\n1,0.0,0,1,1,1\n")).is_err());
    }

    #[test]
    fn distributions() {
        let d = Dist::of(vec![4.0, 1.0, 3.0, 2.0]).unwrap();
        assert_eq!(
            (d.n, d.min, d.median, d.mean, d.max),
            (4, 1.0, 2.5, 2.5, 4.0)
        );
        assert_eq!(
            Dist::of((1..=100).map(f64::from).collect()).unwrap().p99,
            99.0
        );
        assert_eq!(Dist::of(Vec::new()), None);
    }
}
