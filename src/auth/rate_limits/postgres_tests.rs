use super::*;

#[tokio::test]
#[ignore = "Requires a disposable PostgreSQL database in PROXY_TEST_DATABASE_URL"]
async fn key_policy_regressions() -> anyhow::Result<()> {
    db::init_db(&std::env::var("PROXY_TEST_DATABASE_URL")?).await?;
    let store = ClientKeysStore::new();
    let key = store.create("test".into()).await?;
    let id = &key.id;
    anyhow::ensure!(store.is_model_allowed(id, "a").await?);
    store.set_allowed_models(id, vec!["a".into()]).await?;
    // A duplicate aborts the replacement; the old policy must survive intact.
    let failed = store
        .set_allowed_models(id, vec!["b".into(), "b".into()])
        .await;
    anyhow::ensure!(matches!(failed, Err(ProxyError::Database { .. })));
    anyhow::ensure!(store.is_model_allowed(id, "a").await?);
    anyhow::ensure!(!store.is_model_allowed(id, "b").await?);
    store.set_allowed_models(id, vec!["b".into()]).await?;
    anyhow::ensure!(!store.is_model_allowed(id, "a").await?);
    anyhow::ensure!(store.is_model_allowed(id, "b").await?);
    store.set_allowed_models(id, vec![]).await?;
    anyhow::ensure!(store.is_model_allowed(id, "a").await?);
    model_window_costs(&store, id).await?;
    let windows = SubscriptionState::default();
    store
        .set_limits(
            id,
            TokenLimits {
                total_limit: Some(0),
                ..Default::default()
            },
        )
        .await?;
    let exceeded = store
        .check_limits(id, &windows)
        .await
        .expect_err("zero budget");
    anyhow::ensure!(matches!(exceeded, ProxyError::RateLimitExceeded(_)));
    anyhow::ensure!(exceeded.to_openai_response().status() == 429);
    db::get_conn().await?.close().await;
    for result in [
        store.check_limits(id, &windows).await,
        store.check_model_limits(id, "a", &windows).await,
    ] {
        let error = result.expect_err("closed test database");
        anyhow::ensure!(matches!(error, ProxyError::Database { .. }));
        anyhow::ensure!(error.to_openai_response().status() == 500);
        anyhow::ensure!(error.to_anthropic_response().status() == 500);
    }
    Ok(())
}
async fn model_window_costs(store: &ClientKeysStore, id: &str) -> anyhow::Result<()> {
    let models = crate::auth::ModelsStore::new();
    let model = format!("test-{id}");
    models.add(&model, 1., 0., 0., 0.).await?;
    store
        .set_model_limits(
            id,
            &model,
            TokenLimits {
                total_limit: Some(15),
                ..Default::default()
            },
        )
        .await?;
    let windows = SubscriptionState::default();
    let report = |input_tokens| Usage {
        input_tokens,
        ..Default::default()
    };
    store
        .record_model_usage(id, &model, &report(20), &windows)
        .await?;
    // Timestamps have millisecond precision; separate this record from the reset.
    tokio::time::sleep(std::time::Duration::from_millis(2)).await;
    store
        .reset_model_usage(id, &model, UsageResetType::All)
        .await?;
    store
        .record_model_usage(id, &model, &report(10), &windows)
        .await?;
    models
        .update(&model, Some(100.), None, None, None, None)
        .await?;
    let entries = store.get_model_usage(id).await?;
    let [entry] = entries.as_slice() else {
        anyhow::bail!("expected one model")
    };
    for window in [&entry.five_hour, &entry.weekly, &entry.total] {
        assert_eq!((window.input, window.cost_microdollars), (10, 10));
    }
    store.check_model_limits(id, &model, &windows).await?;
    let (_, key_usage) = store.get_usage(id).await?.expect("key exists");
    assert_eq!(
        (key_usage.token_counts.total, key_usage.total_tokens),
        (30, 30)
    );
    Ok(())
}
