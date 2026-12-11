//! Durable changes to a Bot's ongoing duties.

use crate::store::work::UserMessageSource;

pub struct Update {
    pub duties: String,
    pub evidence: String,
    pub source: UserMessageSource,
}
