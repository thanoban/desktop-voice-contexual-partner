//! Speaks a reply while it is still being generated. One thread synthesizes
//! phrases ahead while another plays them in order; both stop with the epoch.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, sync_channel, Receiver, Sender};
use std::sync::Arc;
use std::thread::JoinHandle;

use tauri::AppHandle;

use super::speakable::PhraseSplitter;
use super::{playback, SpeechActivity, SpeechFile, VoiceConfig};
use crate::conversation::controller::TurnLease;

/// Phrases synthesized ahead of the one being played.
const LOOKAHEAD: usize = 2;

pub struct SpeechStream {
    splitter: PhraseSplitter,
    phrases: Option<Sender<String>>,
    worker: Option<JoinHandle<()>>,
    abandoned: Arc<AtomicBool>,
}

impl SpeechStream {
    pub fn start(app: AppHandle, voice: VoiceConfig, epoch: u64) -> Self {
        let (phrases, incoming) = channel();
        let abandoned = Arc::new(AtomicBool::new(false));
        let stop = Arc::clone(&abandoned);
        let worker = std::thread::spawn(move || {
            let halted = || stop.load(Ordering::Acquire) || playback::global().is_cancelled(epoch);
            speak_all(
                incoming,
                &halted,
                || SpeechActivity::begin(&app),
                |text| voice.synthesize(text, epoch),
                |file: SpeechFile| super::play_wav(&file.0, epoch).map(|_| ()),
            );
        });
        Self {
            splitter: PhraseSplitter::default(),
            phrases: Some(phrases),
            worker: Some(worker),
            abandoned,
        }
    }

    pub fn push(&mut self, text: &str) {
        let ready = self.splitter.push(text);
        self.send(ready);
    }

    fn send(&self, ready: Vec<String>) {
        if let Some(sender) = &self.phrases {
            for phrase in ready {
                let _ = sender.send(phrase);
            }
        }
    }

    /// Speak the rest, holding the turn so the workspace cannot change until
    /// playback has ended or was cancelled.
    pub fn finish(mut self, turn: TurnLease) {
        let rest = self.splitter.finish();
        self.send(rest);
        self.phrases = None;
        if let Some(worker) = self.worker.take() {
            std::thread::spawn(move || {
                let _turn = turn;
                let _ = worker.join();
            });
        }
    }
}

impl Drop for SpeechStream {
    /// A stream dropped without `finish` belongs to a failed or cancelled turn.
    fn drop(&mut self) {
        if self.worker.is_some() {
            self.abandoned.store(true, Ordering::Release);
        }
    }
}

fn speak_all<A, F: Send>(
    phrases: Receiver<String>,
    halted: &(dyn Fn() -> bool + Sync),
    begin: impl FnOnce() -> anyhow::Result<A>,
    mut synthesize: impl FnMut(&str) -> anyhow::Result<Option<F>>,
    mut play: impl FnMut(F) -> anyhow::Result<()> + Send,
) {
    let Ok(first) = phrases.recv() else { return };
    if halted() {
        return;
    }
    let _activity = match begin() {
        Ok(activity) => activity,
        Err(error) => {
            tracing::warn!("Speech could not start: {error}");
            return;
        }
    };
    std::thread::scope(|scope| {
        let (ready, queue) = sync_channel::<F>(LOOKAHEAD);
        scope.spawn(move || {
            for file in queue {
                if halted() {
                    return;
                }
                if let Err(error) = play(file) {
                    tracing::warn!("Speech playback stopped: {error}");
                    return;
                }
            }
        });
        for phrase in std::iter::once(first).chain(phrases) {
            if halted() {
                return;
            }
            match synthesize(&phrase) {
                Ok(Some(file)) => {
                    if ready.send(file).is_err() {
                        return;
                    }
                }
                Ok(None) => return,
                Err(error) => {
                    // The engine is misconfigured; repeating it per phrase is noise.
                    tracing::warn!("Speech synthesis stopped: {error}");
                    return;
                }
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    fn queue(phrases: &[&str]) -> Receiver<String> {
        let (sender, receiver) = channel();
        for phrase in phrases {
            sender.send(phrase.to_string()).unwrap();
        }
        receiver
    }

    #[test]
    fn phrases_play_in_order_under_one_activity() {
        let played = Mutex::new(vec![]);
        let begins = Mutex::new(0);
        speak_all(
            queue(&["one", "two", "three", "four"]),
            &|| false,
            || {
                *begins.lock().unwrap() += 1;
                Ok(())
            },
            |text| Ok(Some(text.to_string())),
            |file| {
                played.lock().unwrap().push(file);
                Ok(())
            },
        );
        assert_eq!(*played.lock().unwrap(), ["one", "two", "three", "four"]);
        assert_eq!(*begins.lock().unwrap(), 1);
    }

    #[test]
    fn halting_stops_remaining_phrases() {
        let halted = AtomicBool::new(false);
        let played = Mutex::new(vec![]);
        speak_all(
            queue(&["one", "two", "three", "four", "five", "six"]),
            &|| halted.load(Ordering::Acquire),
            || Ok(()),
            |text| Ok(Some(text.to_string())),
            |file| {
                halted.store(true, Ordering::Release);
                played.lock().unwrap().push(file);
                Ok(())
            },
        );
        assert_eq!(*played.lock().unwrap(), ["one"]);
    }

    #[test]
    fn synthesis_failure_ends_speech_without_playing() {
        let mut attempts = 0;
        speak_all(
            queue(&["one", "two"]),
            &|| false,
            || Ok(()),
            |_| {
                attempts += 1;
                Err::<Option<String>, _>(anyhow::anyhow!("no engine"))
            },
            |_| panic!("nothing to play"),
        );
        assert_eq!(attempts, 1);
    }
}
