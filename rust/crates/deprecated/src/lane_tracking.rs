//! Nudge acknowledgment and roadmap item lifecycle types (were in
//! `runtime/src/lane_events.rs`). Nothing ever used them.

use serde::{Deserialize, Serialize};

/// Nudge state tracking for acknowledgment and deduplication.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NudgeTracking {
    /// Unique nudge/cycle identifier
    pub nudge_id: String,
    /// Timestamp when nudge was first delivered
    pub delivered_at: String,
    /// Whether this nudge has been acknowledged
    pub acknowledged: bool,
    /// Timestamp when acknowledged (if applicable)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub acknowledged_at: Option<String>,
    /// Whether this is a retry of a previous nudge
    pub is_retry: bool,
    /// Original nudge ID if this is a retry
    #[serde(skip_serializing_if = "Option::is_none")]
    pub original_nudge_id: Option<String>,
}

impl NudgeTracking {
    /// Create a new nudge tracking record
    #[must_use]
    pub fn new(nudge_id: impl Into<String>, delivered_at: impl Into<String>) -> Self {
        Self {
            nudge_id: nudge_id.into(),
            delivered_at: delivered_at.into(),
            acknowledged: false,
            acknowledged_at: None,
            is_retry: false,
            original_nudge_id: None,
        }
    }

    /// Create a nudge tracking record for a retry
    #[must_use]
    pub fn retry(
        nudge_id: impl Into<String>,
        delivered_at: impl Into<String>,
        original_nudge_id: impl Into<String>,
    ) -> Self {
        Self {
            nudge_id: nudge_id.into(),
            delivered_at: delivered_at.into(),
            acknowledged: false,
            acknowledged_at: None,
            is_retry: true,
            original_nudge_id: Some(original_nudge_id.into()),
        }
    }

    /// Mark this nudge as acknowledged
    #[must_use]
    pub fn acknowledge(mut self, at: impl Into<String>) -> Self {
        self.acknowledged = true;
        self.acknowledged_at = Some(at.into());
        self
    }
}

/// Classification of nudge types for deduplication logic.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NudgeClassification {
    /// Brand new nudge - first delivery
    New,
    /// Retry of a previous nudge (same content, new delivery)
    Retry,
    /// Stale duplicate - should be ignored
    StaleDuplicate,
}

/// Classify a nudge based on existing tracking records.
#[must_use]
pub fn classify_nudge(
    nudge_id: &str,
    existing_tracking: &[NudgeTracking],
    acknowledged_nudge_ids: &[String],
) -> NudgeClassification {
    // Check if already acknowledged - stale duplicate
    if acknowledged_nudge_ids.iter().any(|id| id == nudge_id) {
        return NudgeClassification::StaleDuplicate;
    }

    // Check if this is a retry of an existing nudge
    for tracking in existing_tracking {
        if tracking.nudge_id == nudge_id {
            // Same ID already seen - check if acknowledged
            if tracking.acknowledged {
                return NudgeClassification::StaleDuplicate;
            }
            // Not acknowledged yet - could be a retry with same ID
            return NudgeClassification::Retry;
        }

        // Check if this nudge is a retry of a tracked nudge
        if tracking.original_nudge_id.as_ref() == Some(&nudge_id.to_string()) {
            return NudgeClassification::StaleDuplicate;
        }
    }

    NudgeClassification::New
}

/// Stable roadmap ID assignment for newly filed pinpoints.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoadmapId {
    /// Canonical unique identifier
    pub id: String,
    /// Timestamp when first filed
    pub filed_at: String,
    /// Whether this is a new filing or update to existing
    pub is_new_filing: bool,
    /// Previous ID if this supersedes or merges another item
    #[serde(skip_serializing_if = "Option::is_none")]
    pub supersedes: Option<String>,
}

impl RoadmapId {
    /// Create a new roadmap ID at filing time
    #[must_use]
    pub fn new_filing(id: impl Into<String>, filed_at: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            filed_at: filed_at.into(),
            is_new_filing: true,
            supersedes: None,
        }
    }

    /// Create an update to an existing roadmap item
    #[must_use]
    pub fn update(id: impl Into<String>, filed_at: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            filed_at: filed_at.into(),
            is_new_filing: false,
            supersedes: None,
        }
    }

    /// Create a roadmap ID that supersedes another
    #[must_use]
    pub fn supersedes(
        id: impl Into<String>,
        filed_at: impl Into<String>,
        previous_id: impl Into<String>,
    ) -> Self {
        Self {
            id: id.into(),
            filed_at: filed_at.into(),
            is_new_filing: true,
            supersedes: Some(previous_id.into()),
        }
    }
}

/// Lifecycle state for roadmap items.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RoadmapLifecycleState {
    /// Newly filed, awaiting acknowledgment
    Filed,
    /// Acknowledged by responsible party
    Acknowledged,
    /// Currently being worked on
    InProgress,
    /// Blocked on external dependency
    Blocked,
    /// Completed successfully
    Done,
    /// No longer relevant, replaced by another item
    Superseded,
}

/// Roadmap item lifecycle state with timestamp tracking.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoadmapLifecycle {
    /// Current lifecycle state
    pub state: RoadmapLifecycleState,
    /// Timestamp of last state change
    pub state_changed_at: String,
    /// Timestamp when first filed
    pub filed_at: String,
    /// Lineage for superseded/merged items
    #[serde(skip_serializing_if = "Vec::is_empty", default)]
    pub lineage: Vec<String>,
}

impl RoadmapLifecycle {
    /// Create a new roadmap lifecycle starting at "filed"
    #[must_use]
    pub fn new_filed(filed_at: impl Into<String>) -> Self {
        let filed_at = filed_at.into();
        Self {
            state: RoadmapLifecycleState::Filed,
            state_changed_at: filed_at.clone(),
            filed_at,
            lineage: Vec::new(),
        }
    }

    /// Transition to a new state
    #[must_use]
    pub fn transition(mut self, new_state: RoadmapLifecycleState, at: impl Into<String>) -> Self {
        self.state = new_state;
        self.state_changed_at = at.into();
        self
    }

    /// Mark as superseded by another item
    #[must_use]
    pub fn superseded_by(mut self, new_item_id: impl Into<String>, at: impl Into<String>) -> Self {
        let new_item_id = new_item_id.into();
        self.lineage.push(new_item_id.clone());
        self.state = RoadmapLifecycleState::Superseded;
        self.state_changed_at = at.into();
        self
    }

    /// Check if this item is in a terminal state (done or superseded)
    #[must_use]
    pub fn is_terminal(&self) -> bool {
        matches!(
            self.state,
            RoadmapLifecycleState::Done | RoadmapLifecycleState::Superseded
        )
    }

    /// Check if this item is active (not terminal)
    #[must_use]
    pub fn is_active(&self) -> bool {
        !self.is_terminal()
    }
}
