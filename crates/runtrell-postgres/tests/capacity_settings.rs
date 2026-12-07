// SPDX-License-Identifier: Apache-2.0
use runtrell::{Capacity, Error, OperationKind, Scheduler, SlotRequest};
use runtrell_postgres::PgStore;

#[tokio::test]
async fn model_and_tool_capacity_above_eight_is_enforced() {
    let url = std::env::var("RUNTRELL_TEST_DATABASE_URL").expect("dedicated database required");
    let pool = runtrell_postgres::pool_options()
        .connect(&url)
        .await
        .unwrap();
    let schema = format!("raised_capacity_{}", uuid::Uuid::new_v4().simple());
    let mut capacity = Capacity::default();
    let limits = [(OperationKind::Model, 12), (OperationKind::Tool, 10)];
    for (kind, limit) in limits {
        capacity.global.insert(kind, limit);
        capacity.tenant.insert(kind, limit);
        capacity.run.insert(kind, limit);
    }

    let store = PgStore::initialize(pool.clone(), &schema, capacity.clone())
        .await
        .unwrap();
    let second = PgStore::connect(pool, &schema, capacity).await.unwrap();
    for (kind, limit) in limits {
        let slot = |index| SlotRequest {
            key: format!("{kind:?}:{index}"),
            tenant: "tenant".into(),
            run: "run".into(),
            kind,
            provider_quota_group: None,
        };
        for index in 0..limit {
            store.acquire(slot(index)).await.unwrap();
        }
        assert_eq!(second.acquire(slot(limit)).await, Err(Error::Backpressure));
        assert_eq!(second.slot_count(kind).await.unwrap(), limit);
        store.release_slot(&slot(0).key).await.unwrap();
        second.acquire(slot(limit)).await.unwrap();
    }
}

#[cfg(target_pointer_width = "64")]
#[tokio::test]
async fn out_of_range_capacity_is_invalid_even_in_lazily_seeded_scopes() {
    let url = std::env::var("RUNTRELL_TEST_DATABASE_URL").expect("dedicated database required");
    let pool = runtrell_postgres::pool_options()
        .connect(&url)
        .await
        .unwrap();
    let schema = format!("invalid_capacity_{}", uuid::Uuid::new_v4().simple());
    let mut capacity = Capacity::default();
    capacity.tenant.insert(OperationKind::Model, usize::MAX);
    assert!(matches!(
        PgStore::initialize(pool.clone(), &schema, capacity.clone()).await,
        Err(Error::Invalid(_))
    ));
    assert!(matches!(
        PgStore::connect(pool, &schema, capacity).await,
        Err(Error::Invalid(_))
    ));
}

#[tokio::test]
async fn existing_slot_scopes_apply_lower_limits_and_drain_held_permits() {
    let url = std::env::var("RUNTRELL_TEST_DATABASE_URL").expect("dedicated database required");
    let pool = runtrell_postgres::pool_options()
        .connect(&url)
        .await
        .unwrap();
    for scope in ["global", "tenant", "run", "quota", "shared_run"] {
        let schema = format!("resize_{}", uuid::Uuid::new_v4().simple());
        let kind = if scope == "shared_run" {
            OperationKind::Run
        } else {
            OperationKind::Model
        };
        let capacity = |limit| {
            let mut capacity = Capacity::default();
            match scope {
                "global" | "shared_run" => capacity.global.insert(kind, limit),
                "tenant" => capacity.tenant.insert(kind, limit),
                "run" => capacity.run.insert(kind, limit),
                _ => capacity.provider_quota.insert("shared".into(), limit),
            };
            capacity
        };
        let slot = |index: usize| SlotRequest {
            key: index.to_string(),
            tenant: if matches!(scope, "shared_run" | "quota" | "global") {
                index.to_string()
            } else {
                "tenant".into()
            },
            run: if scope == "run" {
                "run".into()
            } else {
                index.to_string()
            },
            kind,
            provider_quota_group: (scope == "quota").then(|| "shared".into()),
        };
        let store = PgStore::initialize(pool.clone(), &schema, capacity(3))
            .await
            .unwrap();
        for index in 0..3 {
            store.acquire(slot(index)).await.unwrap();
        }
        drop(store);

        let store = PgStore::initialize(pool.clone(), &schema, capacity(1))
            .await
            .unwrap_or_else(|error| panic!("shrink {scope}: {error:?}"));
        assert_eq!(store.slot_count(kind).await.unwrap(), 3, "{scope}");
        for index in 0..3 {
            assert_eq!(
                store.acquire(slot(3)).await,
                Err(Error::Backpressure),
                "{scope}"
            );
            // Release the low ordinals first so held high ordinals must still count.
            store.release_slot(&slot(index).key).await.unwrap();
        }
        store.acquire(slot(3)).await.unwrap();
        assert_eq!(
            store.acquire(slot(4)).await,
            Err(Error::Backpressure),
            "{scope}"
        );
        drop(store);

        let store = PgStore::initialize(pool.clone(), &schema, capacity(4))
            .await
            .unwrap();
        for index in 4..7 {
            store.acquire(slot(index)).await.unwrap();
        }
        assert_eq!(
            store.acquire(slot(7)).await,
            Err(Error::Backpressure),
            "{scope}"
        );
        drop(store);

        let store = PgStore::initialize(pool.clone(), &schema, capacity(2))
            .await
            .unwrap();
        for index in 3..6 {
            store.release_slot(&slot(index).key).await.unwrap();
        }
        let (first, second) = tokio::join!(store.acquire(slot(7)), store.acquire(slot(8)));
        assert!(
            matches!(
                (first, second),
                (Ok(()), Err(Error::Backpressure)) | (Err(Error::Backpressure), Ok(()))
            ),
            "{scope}"
        );
        assert_eq!(store.slot_count(kind).await.unwrap(), 2);
    }
}

#[tokio::test]
async fn existing_queue_scopes_apply_lower_limits_and_drain_entries() {
    use runtrell::{QueueEntry, SchedulingPolicy};

    let url = std::env::var("RUNTRELL_TEST_DATABASE_URL").expect("dedicated database required");
    let pool = runtrell_postgres::pool_options()
        .connect(&url)
        .await
        .unwrap();
    for global in [true, false] {
        let schema = format!("resize_queue_{}", uuid::Uuid::new_v4().simple());
        let capacity = |limit| {
            let mut capacity = Capacity::default();
            if global {
                capacity.queue = limit;
            } else {
                capacity.tenant_queue = limit;
            }
            capacity
        };
        let entry = |index: usize| QueueEntry {
            key: index.to_string(),
            tenant: if global {
                index.to_string()
            } else {
                "tenant".into()
            },
            scheduling: SchedulingPolicy::default(),
            deadline: 100,
        };
        let store = PgStore::initialize(pool.clone(), &schema, capacity(3))
            .await
            .unwrap();
        for index in 0..3 {
            store.enqueue(entry(index)).await.unwrap();
        }
        drop(store);

        let store = PgStore::initialize(pool.clone(), &schema, capacity(1))
            .await
            .unwrap();
        assert_eq!(store.queue_len().await.unwrap(), 3);
        for index in 0..3 {
            assert_eq!(store.enqueue(entry(3)).await, Err(Error::Backpressure));
            assert_eq!(
                store.dequeue(0).await.unwrap().unwrap().key,
                entry(index).key
            );
        }
        store.enqueue(entry(3)).await.unwrap();
        assert_eq!(store.enqueue(entry(4)).await, Err(Error::Backpressure));
        drop(store);

        let store = PgStore::initialize(pool.clone(), &schema, capacity(4))
            .await
            .unwrap();
        for index in 4..7 {
            store.enqueue(entry(index)).await.unwrap();
        }
        assert_eq!(store.enqueue(entry(7)).await, Err(Error::Backpressure));
    }
}
