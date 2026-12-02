//! Lock screen, trusted prompts and the authentication broker.

/// True when `$t` implements `Debug`. Inherent constants win over trait ones,
/// so the answer is exact without nightly features.
#[cfg(test)]
macro_rules! implements_debug {
    ($t:ty) => {{
        trait Absent {
            const IMPLEMENTED: bool = false;
        }
        impl<T> Absent for T {}
        struct Probe<T>(std::marker::PhantomData<T>);
        #[allow(dead_code)]
        impl<T: std::fmt::Debug> Probe<T> {
            const IMPLEMENTED: bool = true;
        }
        <Probe<$t>>::IMPLEMENTED
    }};
}

pub mod password;

pub mod pam;

pub mod authd;

pub mod ui;
