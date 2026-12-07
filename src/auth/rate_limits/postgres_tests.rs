use super::*;

#[tokio::test]
#[ignore = "Requires a disposable PostgreSQL database in PROXY_TEST_DATABASE_URL"]
async fn key_policy_regressions() -> anyhow::Result<()> {
    db::init_db(&std::env::var("PROXY_TEST_DATABASE_URL")?).await?;
    let store = ClientKeysStore::new();
    let key = store.create("test".into()).await?;
    let id = &key.id;
    assert!(store.is_model_allowed(id, "a").await?);
    store.set_allowed_models(id, vec!["a".into()]).await?;
    // A duplicate aborts the replacement; the old policy must survive intact.
    let failed = store
        .set_allowed_models(id, vec!["b".into(), "b".into()])
        .await;
    assert!(matches!(failed, Err(ProxyError::Database { .. })));
    assert!(store.is_model_allowed(id, "a").await?);
    assert!(!store.is_model_allowed(id, "b").await?);
    store.set_allowed_models(id, vec!["b".into()]).await?;
    assert!(!store.is_model_allowed(id, "a").await?);
    assert!(store.is_model_allowed(id, "b").await?);
    store.set_allowed_models(id, vec![]).await?;
    assert!(store.is_model_allowed(id, "a").await?);
    Ok(())
}
