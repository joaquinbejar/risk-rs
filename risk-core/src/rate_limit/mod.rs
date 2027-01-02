//! Deterministic, allocation-free rate limiters and Order-to-Trade Ratio (OTR)
//! controls (ADR 0004 §3).
//!
//! All limiters use caller-supplied [`TimestampNs`](crate::TimestampNs), zero wall clocks,
//! zero division on token-bucket refills, and treat backward timestamps (`now < last`) safely
//! without resetting windows or refilling tokens.

mod action_quota;
mod otr;
mod token_bucket;
mod window;

pub use action_quota::{
    ACTION_QUOTA_TRACKED_EVENTS, ActionQuota, ActionQuotaConfig, ActionQuotaReport,
    ActionQuotaStatus, QuotaAction, QuotaActionClass, ReportedCredit,
};
pub use otr::{OtrConfig, check_otr};
pub use token_bucket::ScaledTokenBucket;
pub use window::{BucketedSlidingWindow, RingSlidingWindow};
