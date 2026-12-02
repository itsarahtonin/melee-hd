//! Windows Multimedia Class Scheduler Service (MMCSS) `"Games"` thread priority guard.
//!
//! Registering the player's latency-sensitive threads (the main event loop, the HFR tick thread,
//! and the async scene-load worker) in the `"Games"` task class keeps ticks on time when other
//! processes compete for CPU. On non-Windows targets this is a zero-cost no-op.

#[cfg(not(windows))]
use std::marker::PhantomData;

#[cfg(test)]
std::thread_local! {
    static ACTIVE_DEPTH: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

/// RAII guard for an MMCSS `"Games"` thread registration (`AvSetMmThreadCharacteristicsW`).
///
/// The guard is `!Send` and `!Sync` because `AvRevertMmThreadCharacteristics` must run on the
/// thread that registered. Registration is best-effort and never panics if Windows declines it.
pub struct GamesPriority {
    #[cfg(windows)]
    handle: windows_sys::Win32::Foundation::HANDLE,
    #[cfg(not(windows))]
    _not_send: PhantomData<*mut ()>,
}

/// Registers the current thread in the Windows MMCSS `"Games"` class until the returned guard is
/// dropped.
pub fn boost_game_thread() -> GamesPriority {
    #[cfg(windows)]
    {
        // UTF-16 null-terminated "Games".
        const GAMES: [u16; 6] = [
            b'G' as u16,
            b'a' as u16,
            b'm' as u16,
            b'e' as u16,
            b's' as u16,
            0,
        ];
        let mut task_index = 0u32;
        // SAFETY: `GAMES` is a valid null-terminated UTF-16 string and `task_index` is a valid
        // writable `u32` out-parameter. Returns null on failure without panicking.
        let handle = unsafe {
            windows_sys::Win32::System::Threading::AvSetMmThreadCharacteristicsW(
                GAMES.as_ptr(),
                &mut task_index,
            )
        };
        #[cfg(test)]
        if !handle.is_null() {
            ACTIVE_DEPTH.with(|d| d.set(d.get() + 1));
        }
        GamesPriority { handle }
    }
    #[cfg(not(windows))]
    {
        #[cfg(test)]
        ACTIVE_DEPTH.with(|d| d.set(d.get() + 1));
        GamesPriority {
            _not_send: PhantomData,
        }
    }
}

/// Rayon thread-pool `spawn_handler` that holds a [`GamesPriority`] guard for the lifetime of
/// each spawned worker thread.
pub fn spawn_boosted(thread: rayon::ThreadBuilder) -> std::io::Result<()> {
    let mut builder = std::thread::Builder::new();
    if let Some(name) = thread.name() {
        builder = builder.name(name.to_owned());
    }
    if let Some(stack_size) = thread.stack_size() {
        builder = builder.stack_size(stack_size);
    }
    builder.spawn(move || {
        let _fp = crate::ResetFpMode;
        let _priority = boost_game_thread();
        thread.run();
    })?;
    Ok(())
}

impl GamesPriority {
    /// Whether this guard currently holds an active Windows MMCSS registration.
    #[cfg(test)]
    pub fn is_active(&self) -> bool {
        #[cfg(windows)]
        {
            !self.handle.is_null()
        }
        #[cfg(not(windows))]
        {
            false
        }
    }

    #[cfg(windows)]
    fn revert_inner(&mut self) -> bool {
        if self.handle.is_null() {
            return false;
        }
        let handle = std::mem::replace(&mut self.handle, std::ptr::null_mut());
        #[cfg(test)]
        ACTIVE_DEPTH.with(|d| d.set(d.get().saturating_sub(1)));
        // SAFETY: `handle` was returned by `AvSetMmThreadCharacteristicsW` on this thread and
        // `GamesPriority` is `!Send`/`!Sync`, so this runs on the registering thread at most once.
        unsafe {
            windows_sys::Win32::System::Threading::AvRevertMmThreadCharacteristics(handle) != 0
        }
    }

    /// Explicitly reverts the MMCSS registration and reports whether Windows confirmed it.
    #[cfg(all(test, windows))]
    pub fn revert(mut self) -> bool {
        self.revert_inner()
    }
}

impl Drop for GamesPriority {
    fn drop(&mut self) {
        #[cfg(windows)]
        {
            let _ = self.revert_inner();
        }
        #[cfg(not(windows))]
        {
            #[cfg(test)]
            ACTIVE_DEPTH.with(|d| d.set(d.get().saturating_sub(1)));
        }
    }
}

/// Whether the current thread holds at least one active [`GamesPriority`] guard.
#[cfg(test)]
pub fn active_on_current_thread() -> bool {
    ACTIVE_DEPTH.with(|d| d.get() > 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(windows)]
    #[test]
    fn games_priority_registers_and_reverts_cleanly() {
        std::thread::spawn(|| {
            assert!(!active_on_current_thread());
            let guard = boost_game_thread();
            assert!(
                guard.is_active(),
                "AvSetMmThreadCharacteristicsW(\"Games\") should return a non-null handle"
            );
            assert!(active_on_current_thread());
            assert!(
                guard.revert(),
                "AvRevertMmThreadCharacteristics should succeed for an active handle"
            );
            assert!(!active_on_current_thread());

            // Dropping an inactive guard is a safe no-op.
            let inactive = GamesPriority {
                handle: std::ptr::null_mut(),
            };
            assert!(!inactive.is_active());
            drop(inactive);
            assert!(!active_on_current_thread());
        })
        .join()
        .expect("mmcss test thread");
    }

    #[cfg(not(windows))]
    #[test]
    fn non_windows_boost_is_noop() {
        std::thread::spawn(|| {
            assert!(!active_on_current_thread());
            let guard = boost_game_thread();
            assert!(!guard.is_active());
            assert!(active_on_current_thread());
            drop(guard);
            assert!(!active_on_current_thread());
        })
        .join()
        .expect("non-windows priority test thread");
    }

    #[test]
    fn games_priority_reverts_on_unwind() {
        std::thread::spawn(|| {
            assert!(!active_on_current_thread());
            let panicked = std::panic::catch_unwind(|| {
                let guard = boost_game_thread();
                #[cfg(windows)]
                assert!(
                    guard.is_active(),
                    "MMCSS registration must be active before unwind"
                );
                assert!(active_on_current_thread());
                let _keep = guard;
                panic!("simulated unwind while holding GamesPriority");
            });
            assert!(panicked.is_err());
            assert!(
                !active_on_current_thread(),
                "GamesPriority must revert on panic unwind"
            );

            // Re-registering on the same thread after unwind still succeeds cleanly.
            let again = boost_game_thread();
            #[cfg(windows)]
            {
                assert!(again.is_active());
                assert!(again.revert());
            }
            #[cfg(not(windows))]
            drop(again);
            assert!(!active_on_current_thread());
        })
        .join()
        .expect("mmcss unwind test thread");
    }
}
