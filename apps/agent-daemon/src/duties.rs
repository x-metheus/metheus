//! Durable changes to a Bot's ongoing duties.

use crate::store::work::UserMessageSource;

pub(crate) struct Update {
    pub(crate) duties: String,
    pub(crate) evidence: String,
    pub(crate) source: UserMessageSource,
}
