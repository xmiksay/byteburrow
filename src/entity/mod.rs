pub mod app_password;
pub mod audio;
pub mod contact;
pub mod dav_lock;
pub mod entry;
pub mod face;
pub mod ftp_drop;
pub mod group;
pub mod group_user;
pub mod meta;
pub mod photo;
pub mod shared;
pub mod storage;
pub mod tag;
pub mod task;
pub mod thumbnail;
pub mod token;
pub mod user;
pub mod video;
pub mod worker;

use sea_orm::prelude::Uuid;

/// A fresh primary key. Every surrogate key is a UUIDv7 generated here, not
/// by the database (#93): time-ordered, so `ORDER BY id` is creation-time
/// order — millisecond precision, monotonic per process, and made before the
/// INSERT, so concurrent writers may commit out of id order; deterministic.
pub fn new_id() -> Uuid {
    Uuid::now_v7()
}

/// `ActiveModelBehavior` that fills a `NotSet` `id` with [`new_id`] on
/// insert. It covers `ActiveModel::insert`/`save`; `Entity::insert(..)`,
/// `insert_many` and raw SQL bypass it and must set the id themselves (the
/// column has no default, so a forgotten id fails the insert).
macro_rules! uuid_pk_behavior {
    () => {
        #[async_trait::async_trait]
        impl ActiveModelBehavior for ActiveModel {
            async fn before_save<C>(mut self, _db: &C, insert: bool) -> Result<Self, DbErr>
            where
                C: ConnectionTrait,
            {
                if insert && self.id.is_not_set() {
                    self.id = sea_orm::ActiveValue::Set(crate::entity::new_id());
                }
                Ok(self)
            }
        }
    };
}
pub(crate) use uuid_pk_behavior;

#[cfg(test)]
mod tests {
    #[test]
    fn new_ids_are_v7_and_time_ordered() {
        let a = super::new_id();
        let b = super::new_id();
        assert_eq!(a.get_version_num(), 7);
        assert!(a < b);
    }
}
