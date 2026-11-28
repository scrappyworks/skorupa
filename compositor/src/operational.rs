//! The journal sees the static event code and message only. Other subscribers
//! can inspect the diagnostic fields when embedding the compositor.

macro_rules! operational_warning {
    ($code:literal, $message:literal $(, $($fields:tt)+)?) => {
        tracing::event!(
            name: $message,
            target: concat!("skorupa.ops.", $code),
            tracing::Level::WARN,
            { $($($fields)+)? }
        )
    };
}
