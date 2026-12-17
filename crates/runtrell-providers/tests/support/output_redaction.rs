// SPDX-License-Identifier: Apache-2.0
// Included by the OpenAI image acceptance module.

#[tokio::test]
async fn provider_echoes_are_excluded_from_image_receipts_and_artifacts() {
    let _outcomes = runtrell::test_outcomes::guard();
    let echoed = "TEST-KEY-DO-NOT-PRINT receipt-private@example.invalid";
    let raw = json!({"error":{
        "type":"invalid_request_error","code":"invalid_value","param":"size","message":echoed
    }});
    let (url, rejected) = server(400, "x-request-id: req_safe\r\n", raw).await;
    let (tool, ctx) = fixture(image_config(url), ImageAction::Generate).await;
    let input = json!({"prompt":"draw"});
    let binding = digest(&json!([
        ctx.claim.run,
        ctx.operation,
        ctx.attempt,
        input,
        tool.provider.identity(),
        tool.config,
        tool.resolver.limits,
        tool.output_access.namespace()
    ]));
    let result = tool.invoke(&ctx, input.clone()).await.unwrap();
    assert!(matches!(result, ExternalResult::Failed { .. }));
    let staged = tool
        .resolver
        .store
        .staged(&tool.output_access, &format!("image-result-{binding}"))
        .unwrap();
    assert_eq!(staged.class, DataClass::Checkpoint);
    let StoredBody::Inline(bytes) = staged.body else {
        panic!("image receipt should contain the persisted provider result");
    };
    let receipt: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(receipt["result"], serde_json::to_value(&result).unwrap());
    assert!(String::from_utf8_lossy(&bytes).contains("req_safe"));
    for marker in echoed.split_whitespace() {
        assert!(!String::from_utf8_lossy(&bytes).contains(marker));
    }
    assert_eq!(
        tool.lookup(&ctx, input.clone()).await.unwrap(),
        Lookup::Found(result)
    );
    assert_eq!(rejected.await.unwrap().len(), 1);

    let mut response = image_response();
    response["data"][0]["revised_prompt"] = json!(echoed);
    let (url, generated) = server(200, "", response).await;
    let (tool, ctx) = fixture(image_config(url), ImageAction::Generate).await;
    let ExternalResult::Applied { output, .. } = tool.invoke(&ctx, input).await.unwrap() else {
        panic!("expected the provider image to be saved");
    };
    let [ImageReference::Artifact(artifact)] =
        serde_json::from_value::<[ImageReference; 1]>(output["image_inputs"].clone()).unwrap()
    else {
        panic!("the provider image must use the real Artifact store");
    };
    let stored = tool
        .resolver
        .store
        .read_artifact(&tool.output_access, &artifact, 0, 4096)
        .await
        .unwrap();
    assert_eq!(stored.bytes(), png().as_slice());
    let outsider = Namespace {
        owner: RunHandle {
            tenant: artifact.owner.owner.tenant.clone(),
            id: "other-run".into(),
        },
        agent: artifact.owner.agent.clone(),
    };
    assert_ne!(outsider.owner, artifact.owner.owner);
    let cross_run = Access::for_actor(outsider, artifact.owner.clone());
    assert_eq!(
        tool.resolver
            .store
            .read_artifact(&cross_run, &artifact, 0, 4096)
            .await
            .unwrap_err(),
        Error::PermissionDenied
    );
    for marker in echoed.split_whitespace() {
        assert!(!serde_json::to_string(&output).unwrap().contains(marker));
    }
    assert_eq!(generated.await.unwrap().len(), 1);
}
