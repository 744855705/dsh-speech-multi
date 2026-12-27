//! A cloneable cancellation flag that wakes every waiter once it is set.

use std::fmt;
use std::sync::{Arc, Mutex, Weak};

use tokio::sync::watch;

struct TreeNode {
    cancelled: watch::Sender<bool>,
    children: Mutex<Vec<Weak<TreeNode>>>,
}

impl TreeNode {
    fn cancel(&self) {
        self.cancelled.send_replace(true);
        let children: Vec<Arc<TreeNode>> = {
            let mut guard = self
                .children
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            guard.retain(|child| child.strong_count() > 0);
            guard.iter().filter_map(Weak::upgrade).collect()
        };
        for child in children {
            child.cancel();
        }
    }
}

/// Cooperative cancellation token shared by downloads, lock waits and servers.
#[derive(Clone)]
pub struct CancellationToken {
    node: Arc<TreeNode>,
}

impl Default for CancellationToken {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Debug for CancellationToken {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("CancellationToken")
            .field("cancelled", &self.is_cancelled())
            .finish()
    }
}

impl CancellationToken {
    /// Create a token that has not been cancelled.
    #[must_use]
    pub fn new() -> Self {
        let (sender, _receiver) = watch::channel(false);
        Self {
            node: Arc::new(TreeNode {
                cancelled: sender,
                children: Mutex::new(Vec::new()),
            }),
        }
    }

    /// Create a child token that is cancelled when this token or the child itself is cancelled.
    #[must_use]
    pub fn child_token(&self) -> Self {
        let child = Self::new();
        {
            let mut guard = self
                .node
                .children
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            if self.is_cancelled() {
                drop(guard);
                child.cancel();
                return child;
            }
            guard.push(Arc::downgrade(&child.node));
        }
        if self.is_cancelled() {
            child.cancel();
        }
        child
    }

    /// Cancel the token and every descendant; every current and future waiter resolves immediately.
    pub fn cancel(&self) {
        self.node.cancel();
    }

    /// Whether the token has already been cancelled.
    #[must_use]
    pub fn is_cancelled(&self) -> bool {
        *self.node.cancelled.borrow()
    }

    /// Resolve when the token is cancelled.
    pub async fn cancelled(&self) {
        let mut receiver = self.node.cancelled.subscribe();
        loop {
            if *receiver.borrow_and_update() {
                return;
            }
            if receiver.changed().await.is_err() {
                return;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn child_token_is_cancelled_with_parent_and_on_its_own() {
        let parent = CancellationToken::new();
        let child = parent.child_token();
        let sibling = parent.child_token();
        assert!(!child.is_cancelled());
        parent.cancel();
        assert!(child.is_cancelled());
        assert!(sibling.is_cancelled());
        child.cancelled().await;

        let other = CancellationToken::new();
        let nested = other.child_token();
        nested.cancel();
        assert!(nested.is_cancelled());
        assert!(!other.is_cancelled());

        let already = CancellationToken::new();
        already.cancel();
        assert!(already.child_token().is_cancelled());
    }
}
