//! The log filter every voxtype binary starts with.

use tracing_subscriber::EnvFilter;

/// The filter `RUST_LOG` asks for, or `default` when it is unset, empty or
/// not a valid filter.
///
/// An empty `RUST_LOG` counts as unset. tracing-subscriber reads an empty
/// value as a filter with no directives, which turns off every log line,
/// warnings and errors included, so `RUST_LOG=` in a shell or a unit file
/// would silence voxtype instead of leaving its default alone. Nix's
/// `buildRustPackage` exports an empty `RUST_LOG` into every build, which
/// hid the warnings that the integration tests check for.
pub fn env_filter(default: &str) -> EnvFilter {
    filter_from(std::env::var("RUST_LOG").ok().as_deref(), default)
}

fn filter_from(rust_log: Option<&str>, default: &str) -> EnvFilter {
    rust_log
        .filter(|value| !value.trim().is_empty())
        .and_then(|value| EnvFilter::try_new(value).ok())
        .unwrap_or_else(|| EnvFilter::new(default))
}

/// Send what libasound and whisper.cpp print into voxtype's own log.
///
/// Both libraries write to stderr by default, past `RUST_LOG` and `-q`, which
/// put about 20 lines into the journal on every recording (#1098). Once
/// routed, whisper.cpp's lines arrive under the `whisper_rs` targets at their
/// own level, so the default filter keeps its warnings and errors and drops
/// the rest, and ALSA's arrive at debug under `voxtype::alsa`, where `-v`
/// shows them. `RUST_LOG=voxtype=debug,whisper_rs=info` brings back both.
///
/// Call once, after the subscriber is installed.
pub fn route_native_logs() {
    whisper_rs::install_logging_hooks();
    #[cfg(target_os = "linux")]
    alsa::route_errors();
}

#[cfg(target_os = "linux")]
mod alsa {
    use std::ffi::{c_char, c_int, CStr};

    type Handler = unsafe extern "C" fn(*const c_char, c_int, *const c_char, c_int, *const c_char);
    type VariadicHandler =
        unsafe extern "C" fn(*const c_char, c_int, *const c_char, c_int, *const c_char, ...);

    pub(super) fn route_errors() {
        let handler: Handler = log_error;
        // SAFETY: libasound calls its error handler with a printf-style
        // variadic signature, which stable Rust cannot define. On the Linux
        // ABIs voxtype ships (x86_64 and aarch64) a variadic call passes the
        // five named arguments exactly as a non-variadic call does, and
        // `log_error` never reads past them.
        unsafe {
            let handler = std::mem::transmute::<Handler, VariadicHandler>(handler);
            alsa_sys::snd_lib_error_set_handler(Some(handler));
        }
    }

    /// Logs the call site and the unformatted message: the arguments that
    /// would fill in its `%s` and `%d` are the variadic ones.
    unsafe extern "C" fn log_error(
        file: *const c_char,
        line: c_int,
        function: *const c_char,
        err: c_int,
        fmt: *const c_char,
    ) {
        // SAFETY: libasound passes NUL-terminated strings (or null) that
        // live for the duration of the call; each is copied out here.
        let text = |ptr: *const c_char| {
            if ptr.is_null() {
                String::new()
            } else {
                unsafe { CStr::from_ptr(ptr) }
                    .to_string_lossy()
                    .into_owned()
            }
        };
        tracing::debug!(
            target: "voxtype::alsa",
            "{}:{} ({}) {} [err {}]",
            text(file),
            line,
            text(function),
            text(fmt).trim_end(),
            err
        );
    }
}

#[cfg(test)]
mod tests {
    use super::filter_from;
    use tracing_subscriber::filter::LevelFilter;

    #[test]
    fn unset_or_empty_rust_log_keeps_the_default() {
        for rust_log in [None, Some(""), Some("  ")] {
            assert_eq!(
                filter_from(rust_log, "voxtype=info,warn").max_level_hint(),
                Some(LevelFilter::INFO),
                "{rust_log:?}"
            );
        }
    }

    #[test]
    fn a_valid_rust_log_wins_and_an_invalid_one_falls_back() {
        assert_eq!(
            filter_from(Some("error"), "voxtype=info,warn").max_level_hint(),
            Some(LevelFilter::ERROR)
        );
        assert_eq!(
            filter_from(Some("voxtype=notalevel"), "voxtype=info,warn").max_level_hint(),
            Some(LevelFilter::INFO)
        );
    }

    /// whisper.cpp's lines reach the subscriber instead of stderr. A missing
    /// model is enough to make it log, at error.
    #[test]
    fn whisper_cpp_logs_go_through_tracing() {
        if !crate::test_support::own_process(
            "logging::tests::whisper_cpp_logs_go_through_tracing",
            |_| {},
        ) {
            return;
        }
        let log = crate::test_support::LogCapture::at(tracing::Level::DEBUG);
        super::route_native_logs();
        let missing = whisper_rs::WhisperContext::new_with_params(
            "/nonexistent/voxtype-test-model.bin",
            whisper_rs::WhisperContextParameters::default(),
        );
        assert!(missing.is_err());
        assert!(log.text().contains("whisper_"), "{}", log.text());
    }

    /// libasound's error lines reach the subscriber at debug instead of
    /// stderr. Opening a PCM that no configuration defines makes it log.
    #[cfg(target_os = "linux")]
    #[test]
    fn alsa_errors_go_through_tracing_at_debug() {
        if !crate::test_support::own_process(
            "logging::tests::alsa_errors_go_through_tracing_at_debug",
            |_| {},
        ) {
            return;
        }
        let log = crate::test_support::LogCapture::at(tracing::Level::DEBUG);
        super::route_native_logs();
        let mut pcm = std::ptr::null_mut();
        // SAFETY: a valid out pointer and a NUL-terminated name; the open
        // fails, so there is no handle to close.
        let opened = unsafe {
            alsa_sys::snd_pcm_open(
                &mut pcm,
                c"voxtype_test_no_such_pcm".as_ptr(),
                alsa_sys::SND_PCM_STREAM_CAPTURE,
                0,
            )
        };
        assert!(opened < 0);
        let text = log.text();
        assert!(text.contains("DEBUG"), "{text}");
        assert!(text.contains("Unknown PCM"), "{text}");
    }
}
