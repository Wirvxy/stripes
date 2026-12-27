//! What to do when capturing or encoding fails. Pure decisions, so they can be tested without a GPU.
//!
//! The graphics driver serves the whole PC. After it has failed once, asking it again right away can
//! make things worse for everybody, so each failure earns a longer pause, the hardware encoder is not
//! used again, and after a few failures the stream stays off until a person says otherwise.
use std::collections::VecDeque;
use std::time::Duration;
use windows::core::{Error, HRESULT};
use windows::Win32::Foundation::E_ACCESSDENIED;
use windows::Win32::Graphics::Dxgi::*;

/// Our own code for a driver that did not answer in time.
pub const STUCK: HRESULT = HRESULT(0xA004_0001_u32 as i32);
/// Our own code for a hardware encoder that failed in any other way.
pub const ENCODER: HRESULT = HRESULT(0xA004_0002_u32 as i32);

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Fault {
    /// The desktop is out of reach for a moment: lock screen, administrator prompt, new resolution,
    /// monitor switched off. Says nothing against the driver.
    Away,
    /// The driver was reset, crashed or does not answer.
    Driver,
    Other,
}

pub fn classify(e: &Error) -> Fault {
    match e.code() {
        DXGI_ERROR_ACCESS_LOST
        | DXGI_ERROR_SESSION_DISCONNECTED
        | DXGI_ERROR_MODE_CHANGE_IN_PROGRESS
        | DXGI_ERROR_NOT_CURRENTLY_AVAILABLE
        | DXGI_ERROR_NOT_FOUND
        | E_ACCESSDENIED => Fault::Away,
        DXGI_ERROR_DEVICE_REMOVED
        | DXGI_ERROR_DEVICE_HUNG
        | DXGI_ERROR_DEVICE_RESET
        | DXGI_ERROR_DRIVER_INTERNAL_ERROR
        | STUCK
        | ENCODER => Fault::Driver,
        _ => Fault::Other,
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Next {
    Retry(Duration),
    /// No more attempts until `Recovery::allow_again`.
    Stop,
}

/// Failures older than this no longer count.
const MEMORY: Duration = Duration::from_secs(15 * 60);
const DRIVER: [Duration; 2] = [Duration::from_secs(10), Duration::from_secs(60)];
const OTHER: [Duration; 4] = [Duration::from_secs(1), Duration::from_secs(3), Duration::from_secs(10), Duration::from_secs(30)];
const AWAY_FIRST: Duration = Duration::from_millis(250);
const AWAY_MOST: Duration = Duration::from_secs(4);

#[derive(Default)]
pub struct Recovery {
    /// When the last driver failures and the last other failures happened.
    driver: VecDeque<Duration>,
    other: VecDeque<Duration>,
    away: u32,
    software: bool,
    stopped: bool,
}

impl Recovery {
    /// `now` is any clock that only moves forward.
    pub fn failed(&mut self, fault: Fault, now: Duration) -> Next {
        let (list, pauses): (_, &[Duration]) = match fault {
            Fault::Away => {
                let pause = AWAY_FIRST * 2u32.pow(self.away.min(8));
                self.away += 1;
                return Next::Retry(pause.min(AWAY_MOST));
            }
            Fault::Driver => {
                self.software = true;
                (&mut self.driver, &DRIVER)
            }
            Fault::Other => (&mut self.other, &OTHER),
        };
        list.retain(|t| now.saturating_sub(*t) < MEMORY);
        list.push_back(now);
        match pauses.get(list.len() - 1) {
            Some(p) => Next::Retry(*p),
            None => {
                self.stopped = true;
                Next::Stop
            }
        }
    }

    /// The desktop could be captured again.
    pub fn captured(&mut self) {
        self.away = 0;
    }

    /// The driver has failed since the program started, so its encoder is not to be trusted.
    pub fn software(&self) -> bool {
        self.software
    }

    pub fn stopped(&self) -> bool {
        self.stopped
    }

    /// The user wants another try. The hardware encoder stays off.
    pub fn allow_again(&mut self) {
        self.stopped = false;
        self.driver.clear();
        self.other.clear();
        self.away = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn secs(s: u64) -> Duration {
        Duration::from_secs(s)
    }

    #[test]
    fn a_driver_failure_is_never_answered_at_once() {
        for code in [DXGI_ERROR_DEVICE_REMOVED, DXGI_ERROR_DEVICE_HUNG, DXGI_ERROR_DEVICE_RESET, DXGI_ERROR_DRIVER_INTERNAL_ERROR, STUCK, ENCODER] {
            assert_eq!(classify(&Error::from(code)), Fault::Driver);
        }
        let mut r = Recovery::default();
        assert!(!r.software());
        assert_eq!(r.failed(Fault::Driver, secs(100)), Next::Retry(secs(10)));
        assert!(r.software(), "the hardware encoder must not be opened again");
    }

    #[test]
    fn a_driver_that_keeps_failing_is_left_alone() {
        let mut r = Recovery::default();
        assert_eq!(r.failed(Fault::Driver, secs(0)), Next::Retry(secs(10)));
        assert_eq!(r.failed(Fault::Driver, secs(12)), Next::Retry(secs(60)));
        assert_eq!(r.failed(Fault::Driver, secs(75)), Next::Stop);
        assert!(r.stopped());
        r.allow_again();
        assert!(!r.stopped() && r.software());
        assert_eq!(r.failed(Fault::Driver, secs(80)), Next::Retry(secs(10)));
    }

    #[test]
    fn a_failure_long_ago_does_not_count() {
        let mut r = Recovery::default();
        for i in 0..20 {
            assert_eq!(r.failed(Fault::Driver, secs(i * 1000)), Next::Retry(secs(10)));
        }
    }

    #[test]
    fn a_locked_pc_is_waited_for_without_end_and_without_hurry() {
        let mut r = Recovery::default();
        let mut waited = Duration::ZERO;
        let mut attempts = 0;
        while waited < secs(3600) {
            let Next::Retry(p) = r.failed(classify(&Error::from(E_ACCESSDENIED)), waited) else { panic!("gave up") };
            assert!(p >= AWAY_FIRST && p <= AWAY_MOST);
            waited += p;
            attempts += 1;
        }
        assert!(attempts < 910 && !r.stopped() && !r.software());
        r.captured();
        assert_eq!(r.failed(Fault::Away, waited), Next::Retry(AWAY_FIRST));
    }

    #[test]
    fn other_errors_are_retried_a_few_times_only() {
        let mut r = Recovery::default();
        let mut now = secs(0);
        for _ in 0..OTHER.len() {
            let Next::Retry(p) = r.failed(Fault::Other, now) else { panic!("too early") };
            now += p;
        }
        assert_eq!(r.failed(Fault::Other, now), Next::Stop);
        assert!(!r.software());
    }

    /// Whatever happens, there are at most a few attempts in any quarter of an hour.
    #[test]
    fn attempts_are_bounded_in_any_mix() {
        let mut r = Recovery::default();
        let (mut now, mut seed, mut opened) = (secs(0), 7u32, 0);
        while now < MEMORY && !r.stopped() {
            seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12_345);
            let fault = if seed >> 16 & 1 == 0 { Fault::Driver } else { Fault::Other };
            opened += 1;
            if let Next::Retry(p) = r.failed(fault, now) {
                now += p;
            }
        }
        assert!(opened <= DRIVER.len() + OTHER.len() + 1);
    }
}
