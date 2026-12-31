//! `audio_meta` (#99): an audio file's tags or a video file's container
//! probe ([`crate::media`]), read through ranged content requests — the
//! parsers seek over the media data, so a large video costs a few blocks.
//! A format it does not understand completes with an empty result.

use std::cell::RefCell;
use std::io;
use std::ops::Range;
use std::rc::Rc;

use super::{CoreData, Op, OpError, Output};
use crate::api::{Assignment, KIND_AUDIO_META, TaskResult};
use crate::media::{self, RangeReader};

/// The `audio_meta` op.
pub struct AudioMeta;

impl Op for AudioMeta {
    fn kind(&self) -> &'static str {
        KIND_AUDIO_META
    }

    fn run(&self, task: &Assignment, core: &dyn CoreData) -> Result<Output, OpError> {
        let _span = tracing::info_span!("audio_meta", task_id = %task.task_id).entered();
        let result = read_with(task, core, |r| media::probe(r, &task.content_type))?;
        Ok(Output::Json(TaskResult::AudioMeta(Box::new(result))))
    }
}

/// The task's content as `Read + Seek`.
pub(crate) type CoreReader<'a> =
    RangeReader<Box<dyn FnMut(Range<u64>) -> io::Result<Vec<u8>> + 'a>>;

/// Run `f` over the task's content as a [`RangeReader`]. A failed content
/// request is the op's error (retryable, or a lost lease), whatever `f`
/// made of it.
pub(crate) fn read_with<'a, T>(
    task: &'a Assignment,
    core: &'a dyn CoreData,
    f: impl FnOnce(CoreReader<'a>) -> T,
) -> Result<T, OpError> {
    // Shared with the reader's fetch, which `f` may keep until it returns.
    let failed = Rc::new(RefCell::new(None));
    let recorded = failed.clone();
    let fetch = move |r: Range<u64>| {
        let len = r.end - r.start;
        core.content(task.task_id, Some(r), len).map_err(|e| {
            let err = io::Error::other(e.message.clone());
            *recorded.borrow_mut() = Some(e);
            err
        })
    };
    let out = f(RangeReader::new(task.size, Box::new(fetch)));
    match failed.take() {
        Some(e) => Err(e),
        None => Ok(out),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::AudioMetaResult;
    use crate::media::fixtures::{flac, mp4};

    struct Fake(Vec<u8>, Option<OpError>);

    impl CoreData for Fake {
        fn content(
            &self,
            _: uuid::Uuid,
            r: Option<Range<u64>>,
            _: u64,
        ) -> Result<Vec<u8>, OpError> {
            if let Some(e) = &self.1 {
                return Err(e.clone());
            }
            let r = r.expect("ranged");
            Ok(self.0[r.start as usize..r.end as usize].to_vec())
        }
    }

    fn task(content_type: &str, size: usize) -> Assignment {
        Assignment {
            task_id: uuid::Uuid::from_u128(1),
            kind: KIND_AUDIO_META.into(),
            params: serde_json::json!({}),
            content_type: content_type.into(),
            size: size as u64,
            name: None,
        }
    }

    fn result(out: Output) -> AudioMetaResult {
        match out {
            Output::Json(TaskResult::AudioMeta(r)) => *r,
            other => panic!("not an audio_meta result: {other:?}"),
        }
    }

    #[test]
    fn tags_and_probes_come_back_as_the_result() {
        let data = flac(&["ARTIST=Band"], 8000, 8000, None);
        let out = AudioMeta
            .run(&task("audio/flac", data.len()), &Fake(data, None))
            .unwrap();
        assert_eq!(result(out).audio.unwrap().artist.as_deref(), Some("Band"));
        let data = mp4(b"isom", 10, 20, 0, (4, 3), 100);
        let out = AudioMeta
            .run(&task("video/mp4", data.len()), &Fake(data, None))
            .unwrap();
        assert_eq!(result(out).video.unwrap().width, Some(4));
    }

    #[test]
    fn unknown_formats_complete_empty_and_failed_reads_fail_the_task() {
        let out = AudioMeta
            .run(&task("video/x-msvideo", 4), &Fake(b"RIFF".to_vec(), None))
            .unwrap();
        assert_eq!(result(out), AudioMetaResult::default());
        let lost = Fake(vec![0; 64], Some(OpError::lease_lost("404")));
        let err = AudioMeta.run(&task("audio/mpeg", 64), &lost).unwrap_err();
        assert!(err.lease_lost, "{err:?}");
    }
}
