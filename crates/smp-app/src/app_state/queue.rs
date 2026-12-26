use rand::seq::SliceRandom;
use smp_core::{LoopMode, PlaybackItem};

use super::AppState;
use crate::QueueAction::{self, *};

// Use original positions, since even identical tracks are independent entries.
fn order(items: &[PlaybackItem], current: i32, action: QueueAction, index: usize) -> Vec<usize> {
    let mut rows: Vec<_> = (0..items.len()).collect();
    let upcoming = (current + 1) as usize;
    match action {
        Clear => rows.clear(),
        Reverse => rows.reverse(),
        Shuffle => rows[upcoming..].shuffle(&mut rand::rng()),
        Trim => rows.retain(|&i| i as i32 >= current),
        _ if index >= items.len() => {}
        Up if index > 0 => rows.swap(index, index - 1),
        Down if index + 1 < rows.len() => rows.swap(index, index + 1),
        Next if index as i32 != current => {
            rows.remove(index);
            rows.insert(upcoming - usize::from(index < upcoming), index);
        }
        Remove => {
            rows.remove(index);
        }
        RemoveGroup if items[index].group.is_some() => rows.retain(|&i| items[i].group != items[index].group),
        _ => {}
    }
    rows
}

impl AppState {
    pub fn edit_queue(&mut self, action: QueueAction, row: i32) {
        if matches!(action, Stop | Clear)
            && let Some(request) = self.source_request.take()
        {
            request.cancel();
            self.is_busy = false;
        }
        if self.is_busy {
            return;
        }
        match action {
            Stop => return self.stop(),
            Clear => self.mix = None,
            _ if self.is_preparing_track => return,
            StopAfter => {
                self.stop_after = self.is_media_loaded && !self.stop_after;
                self.prefetch_next_track();
                self.refresh_ui();
                return;
            }
            EndMix => {
                self.mix = None;
                self.set_loop_mode(LoopMode::None);
                return;
            }
            _ => {}
        }
        let rows = order(&self.queue, self.current_index, action, row as usize);
        let current = self.current_index as usize;
        let retained = rows.iter().position(|&i| i == current);
        let resume = retained.is_none() && self.is_playing;
        let successor = rows.iter().position(|&i| i > current);
        if retained.is_none() {
            self.stop();
        }
        let mut old: Vec<_> = self.queue.drain(..).map(Some).collect();
        self.queue = rows.into_iter().map(|i| old[i].take().unwrap()).collect();
        if self
            .mix
            .as_ref()
            .is_some_and(|m| !self.queue.iter().any(|item| item.group == Some(m.group)))
        {
            self.mix = None;
        }
        let fallback = if self.queue.is_empty() { -1 } else { 0 };
        self.current_index = retained.or(successor).map_or(fallback, |i| i as i32);
        self.load_queue_into_ui();
        if resume && let Some(next) = successor {
            self.start_track(next);
            return;
        }
        if retained.is_none() {
            self.load_artwork();
            if let Some(item) = self.current_item() {
                self.with_window(|w| w.set_track_title(item.display_name.clone().into()));
            }
        } else if self.is_media_loaded {
            self.update_discord_presence();
            self.prefetch_next_track();
        }
        self.refresh_ui();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn duplicates() -> Vec<PlaybackItem> {
        vec![PlaybackItem::from_file("same.wav"); 5]
    }

    #[test]
    fn move_next_from_either_side_of_current() {
        let q = duplicates();
        assert_eq!(order(&q, 2, Next, 0), [1, 2, 0, 3, 4]);
        assert_eq!(order(&q, 2, Next, 4), [0, 1, 2, 4, 3]);
        assert_eq!(order(&q, 2, Next, 2), [0, 1, 2, 3, 4]);
        assert_eq!(order(&q, 0, Reverse, 0), [4, 3, 2, 1, 0]);
    }

    #[test]
    fn groups_survive_interleaving_and_duplicate_titles() {
        let a = PlaybackItem::from_album_track("same.wav").grouped(PlaybackItem::new_group());
        let b = a.clone().grouped(PlaybackItem::new_group());
        let q = vec![a.clone(), b.clone(), a, b, PlaybackItem::from_file("same.wav")];
        assert_eq!(order(&q, 1, RemoveGroup, 2), [1, 3, 4]);
        assert_eq!(order(&q, 1, RemoveGroup, 4), [0, 1, 2, 3, 4]);
        assert_eq!(order(&q, 1, Remove, 2), [0, 1, 3, 4]);
    }

    #[test]
    fn shuffle_preserves_current_and_past() {
        let q = duplicates();
        let mut rows = order(&q, 1, Shuffle, 0);
        assert_eq!(&rows[..2], &[0, 1]);
        rows.sort();
        assert_eq!(rows, [0, 1, 2, 3, 4]);
        assert_eq!(order(&q, 2, Trim, 0), [2, 3, 4]);
        assert!(order(&q, 2, Clear, 0).is_empty());
    }

    #[test]
    fn arrows_respect_boundaries() {
        let q = duplicates();
        assert_eq!(order(&q, 0, Up, 0), [0, 1, 2, 3, 4]);
        assert_eq!(order(&q, 0, Down, 4), [0, 1, 2, 3, 4]);
        assert_eq!(order(&q, 0, Up, 2), [0, 2, 1, 3, 4]);
        assert_eq!(order(&q, 0, Down, 1), [0, 2, 1, 3, 4]);
    }
}
