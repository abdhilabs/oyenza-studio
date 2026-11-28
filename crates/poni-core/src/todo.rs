//! A small personal task list.

use serde::{Deserialize, Serialize};

pub const MAX_TASK_LEN: usize = 200;
pub const MAX_TASKS: usize = 200;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Task {
    pub id: u64,
    pub text: String,
    pub done: bool,
    pub created_unix: i64,
    #[serde(default)]
    pub done_unix: Option<i64>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TaskList {
    pub tasks: Vec<Task>,
    pub next_id: u64,
}

impl Default for TaskList {
    fn default() -> Self {
        Self { tasks: Vec::new(), next_id: 1 }
    }
}

impl TaskList {
    /// Add a task; returns its id, or `None` for blank text / a full list.
    pub fn add(&mut self, text: &str, now_unix: i64) -> Option<u64> {
        let text: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
        if text.is_empty() || self.tasks.len() >= MAX_TASKS {
            return None;
        }
        let text: String = text.chars().take(MAX_TASK_LEN).collect();
        let id = self.next_id.max(1);
        self.next_id = id + 1;
        self.tasks.push(Task { id, text, done: false, created_unix: now_unix, done_unix: None });
        Some(id)
    }

    /// Change only the wording; blank text and missing tasks leave the list intact.
    pub fn edit(&mut self, id: u64, text: &str) -> bool {
        let text: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
        if text.is_empty() {
            return false;
        }
        let Some(task) = self.tasks.iter_mut().find(|task| task.id == id) else { return false };
        task.text = text.chars().take(MAX_TASK_LEN).collect();
        true
    }

    pub fn toggle(&mut self, id: u64, now_unix: i64) -> bool {
        if let Some(t) = self.tasks.iter_mut().find(|t| t.id == id) {
            t.done = !t.done;
            t.done_unix = if t.done { Some(now_unix) } else { None };
            true
        } else {
            false
        }
    }

    pub fn remove(&mut self, id: u64) -> bool {
        let before = self.tasks.len();
        self.tasks.retain(|t| t.id != id);
        self.tasks.len() != before
    }

    pub fn clear_done(&mut self) -> usize {
        let before = self.tasks.len();
        self.tasks.retain(|t| !t.done);
        before - self.tasks.len()
    }

    pub fn open_count(&self) -> usize {
        self.tasks.iter().filter(|t| !t.done).count()
    }

    /// Tasks completed at or after `day_start_unix`.
    pub fn done_since(&self, day_start_unix: i64) -> usize {
        self.tasks.iter().filter(|t| t.done && t.done_unix.is_some_and(|d| d >= day_start_unix)).count()
    }

    /// "done today / (open + done today)" — e.g. 1/3.
    pub fn today_progress(&self, day_start_unix: i64) -> (usize, usize) {
        let done = self.done_since(day_start_unix);
        (done, done + self.open_count())
    }

    /// Display order: open tasks first (oldest first), then today's done tasks.
    pub fn display_order(&self, day_start_unix: i64) -> Vec<&Task> {
        let mut open: Vec<&Task> = self.tasks.iter().filter(|t| !t.done).collect();
        let mut done: Vec<&Task> = self
            .tasks
            .iter()
            .filter(|t| t.done && t.done_unix.is_some_and(|d| d >= day_start_unix))
            .collect();
        open.sort_by_key(|t| (t.created_unix, t.id));
        done.sort_by_key(|t| std::cmp::Reverse(t.done_unix));
        open.extend(done);
        open
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn add_toggle_remove() {
        let mut l = TaskList::default();
        assert_eq!(l.add("   ", 0), None);
        let a = l.add("  buy   milk ", 10).unwrap();
        let b = l.add("ship poni", 20).unwrap();
        assert_eq!(l.tasks[0].text, "buy milk");
        assert!(l.toggle(a, 100));
        assert_eq!(l.today_progress(50), (1, 2));
        assert_eq!(l.today_progress(200), (0, 1));
        let order: Vec<u64> = l.display_order(50).iter().map(|t| t.id).collect();
        assert_eq!(order, vec![b, a]);
        assert_eq!(l.clear_done(), 1);
        assert!(l.remove(b));
        assert!(!l.remove(b));
    }

    #[test]
    fn edit_preserves_identity_completion_and_validates_text() {
        let mut list = TaskList::default();
        let id = list.add("old wording", 12).unwrap();
        list.toggle(id, 34);
        assert!(list.edit(id, "  Kirim  laporan 日本語 🐈  "));
        let mut expected = list.tasks[0].clone();
        assert_eq!(expected.text, "Kirim laporan 日本語 🐈");
        assert_eq!((expected.id, expected.created_unix, expected.done, expected.done_unix), (id, 12, true, Some(34)));
        assert!(!list.edit(id, "  "));
        assert!(!list.edit(id + 1, "missing"));
        assert_eq!(list.tasks[0], expected);
        assert!(list.edit(id, &"猫".repeat(MAX_TASK_LEN + 10)));
        expected.text = "猫".repeat(MAX_TASK_LEN);
        assert_eq!(list.tasks[0], expected);
        let restored: TaskList = serde_json::from_str(&serde_json::to_string(&list).unwrap()).unwrap();
        assert_eq!(restored, list);
    }

    #[test]
    fn truncates_long_text() {
        let mut l = TaskList::default();
        let id = l.add(&"x".repeat(500), 0).unwrap();
        assert_eq!(l.tasks.iter().find(|t| t.id == id).unwrap().text.len(), MAX_TASK_LEN);
    }

    #[test]
    fn ids_survive_default_zero() {
        let mut l = TaskList { tasks: vec![], next_id: 0 };
        assert_eq!(l.add("a", 0), Some(1));
        assert_eq!(l.add("b", 0), Some(2));
    }
}
