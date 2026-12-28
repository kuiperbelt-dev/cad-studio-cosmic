//! The agent's open permission questions, oldest first. The window shows the
//! oldest and answers each by its own request id.

use engine::agent::session::PermissionRequest;

#[derive(Debug, Default)]
pub struct PermissionQueue(Vec<PermissionRequest>);

impl PermissionQueue {
    pub fn push(&mut self, request: PermissionRequest) {
        self.0.push(request);
    }

    /// The question on show and how many wait behind it.
    pub fn front(&self) -> Option<(&PermissionRequest, usize)> {
        self.0.first().map(|request| (request, self.0.len() - 1))
    }

    /// Take the question `request_id` names; the others stay.
    pub fn take(&mut self, request_id: &str) -> Option<PermissionRequest> {
        let at = self.0.iter().position(|r| r.request_id == request_id)?;
        Some(self.0.remove(at))
    }

    /// Take the question on show.
    pub fn take_front(&mut self) -> Option<PermissionRequest> {
        (!self.0.is_empty()).then(|| self.0.remove(0))
    }

    pub fn clear(&mut self) {
        self.0.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ask(id: &str) -> PermissionRequest {
        PermissionRequest {
            request_id: id.into(),
            title: format!("question {id}"),
            detail: String::new(),
            choices: Vec::new(),
        }
    }

    #[test]
    fn an_answer_removes_only_its_own_question() {
        let mut queue = PermissionQueue::default();
        queue.push(ask("1"));
        queue.push(ask("2"));
        assert_eq!(queue.take("2").unwrap().request_id, "2");
        assert!(queue.take("2").is_none());
        let (shown, waiting) = queue.front().unwrap();
        assert_eq!((shown.request_id.as_str(), waiting), ("1", 0));
    }
}
