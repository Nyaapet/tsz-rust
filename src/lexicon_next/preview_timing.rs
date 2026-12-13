//! One event per preview, including early returns. A review or a poll may
//! re-enter preparation several times, so each interval is accumulated.
use std::time::{Duration, Instant};

#[derive(Clone, Copy)]
pub(super) enum Stage {
    Acquire,
    Authorize,
    ReviewWrite,
    ListLock,
    HoldingLock,
    Review,
    RecordingCheck,
    FormAudioWait,
}

pub(super) struct PreviewTiming {
    request_span: tracing::Span,
    source: &'static str,
    poll_only: bool,
    preparations: usize,
    since: Instant,
    stage: Stage,
    elapsed: [Duration; Stage::FormAudioWait as usize + 1],
    result: &'static str,
}

impl PreviewTiming {
    pub(super) fn new(source: &'static str, poll_only: bool) -> Self {
        Self {
            request_span: tracing::Span::current(),
            source,
            poll_only,
            preparations: 0,
            since: Instant::now(),
            stage: Stage::Acquire,
            elapsed: Default::default(),
            result: "incomplete",
        }
    }

    pub(super) fn enter(&mut self, stage: Stage) {
        let now = Instant::now();
        self.elapsed[self.stage as usize] += now - self.since;
        self.stage = stage;
        self.since = now;
        if matches!(stage, Stage::Authorize) {
            self.preparations += 1;
        }
    }

    pub(super) fn finish(&mut self, can_publish: bool) {
        self.result = if can_publish { "ready" } else { "blocked" };
    }
}

impl Drop for PreviewTiming {
    fn drop(&mut self) {
        use Stage::*;
        self.elapsed[self.stage as usize] += self.since.elapsed();
        let us = |stage: Stage| self.elapsed[stage as usize].as_micros() as u64;
        tracing::info!(
            parent: &self.request_span,
            event = "lexicon_next_preview_timing",
            source = self.source,
            poll_only = self.poll_only,
            result = self.result,
            preparations = self.preparations,
            acquire_us = us(Acquire),
            authorize_us = us(Authorize),
            review_authorize_us = us(ReviewWrite),
            list_lock_us = us(ListLock),
            list_lock_held_us = us(HoldingLock),
            review_us = us(Review),
            recording_check_us = us(RecordingCheck),
            form_audio_wait_us = us(FormAudioWait),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Seek};

    #[test]
    fn cancelled_poll_retains_the_request_and_counts_repeated_preparations() {
        let mut output = tempfile::tempfile().unwrap();
        let subscriber = tracing_subscriber::fmt()
            .with_ansi(false)
            .with_writer(output.try_clone().unwrap())
            .finish();
        tracing::subscriber::with_default(subscriber, || {
            let timer =
                tracing::info_span!("http.request", request_id = "preview-test").in_scope(|| {
                    let mut timer = PreviewTiming::new("http", true);
                    timer.enter(Stage::Authorize);
                    timer.enter(Stage::Review);
                    timer.enter(Stage::Acquire);
                    timer.enter(Stage::Authorize);
                    timer
                });
            drop(timer);
        });
        output.rewind().unwrap();
        let mut log = String::new();
        output.read_to_string(&mut log).unwrap();
        assert!(log.contains("request_id=\"preview-test\""), "{log}");
        assert!(log.contains("preparations=2"));
        assert!(log.contains("poll_only=true"));
        assert!(log.contains("result=\"incomplete\""));
    }
}
