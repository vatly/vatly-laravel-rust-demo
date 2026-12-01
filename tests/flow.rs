//! The whole purchase, in process: the demo's routes, SQLite in memory, and the Vatly mock.
//! The mock queues its signed webhooks and the test posts them through the app's router, the
//! way Vatly's servers would.

use laravel::Application;
use laravel::config::Env;
use laravel::config::database::ConnectionConfig;
use laravel::testing::{MakesConsoleRequests, MakesHttpRequests, TestResponse};
use vatly_mock::MockVatly;

const SECRET: &str = "whsec_demo_e2e";
const EMAIL: &str = "Ada@Example.test";

fn application(mock: &MockVatly) -> Application {
    let mut memory = ConnectionConfig::new("sqlite::memory:");
    memory.max_connections = 1;
    vatly_laravel_rust_demo::configure()
        .replace_env(Env::from_iter([
            ("APP_ENV", "testing"),
            ("APP_URL", "http://demo.test"),
            ("APP_KEY", "base64:dmF0bHktZGVtby10ZXN0LWtleS0zMi1ieXRlcyEhISE="),
            ("VATLY_KEY", "test_demo_key_abcdefghijklmnop"),
            ("VATLY_API_URL", mock.url.as_str()),
            ("VATLY_WEBHOOK_SECRET", SECRET),
        ]))
        .with_config(move |config, _| {
            config.database.default = "primary".into();
            config.database.connections.insert("primary".into(), memory);
        })
        .create()
}

/// Post everything the mock queued to the app's webhook route, as Vatly would.
async fn deliver(app: &Application, mock: &MockVatly) -> Vec<String> {
    let mut names = Vec::new();
    for delivery in mock.take_outbox() {
        app.post("/webhooks/vatly")
            .header("content-type", "application/json")
            .header("Vatly-Signature", &delivery.signature)
            .body(delivery.body)
            .await
            .assert_status(201);
        names.push(delivery.event_name);
    }
    names
}

async fn account(app: &Application) -> TestResponse {
    let response = app.get("/account?email=ada%40example.test").await;
    response.assert_ok();
    response
}

#[tokio::test]
async fn a_visitor_subscribes_pays_cancels_and_resumes() {
    let mock = MockVatly::start().await;
    mock.queue_webhooks(SECRET);
    let plan = mock.add_plan("Pro", 1200, true);
    let app = application(&mock);
    app.command("migrate").await.assert_successful();

    // The plans page lists the mock's plan with a subscribe form.
    app.get("/").await.assert_ok().assert_see("Pro").assert_see("test mode").assert_see(&plan);

    // Subscribing creates a customer and a discounted checkout, then redirects to Vatly.
    // The `Host` header is forged: the redirect URLs Vatly stores must still use `APP_URL`.
    let response = app
        .post("/subscribe")
        .header("host", "attacker.test")
        .form([("email", EMAIL), ("plan_id", plan.as_str()), ("launch_discount", "1")])
        .await;
    response.assert_redirect();
    let location = response.header("location").expect("a redirect to the hosted checkout").to_owned();
    assert!(location.starts_with(&format!("{}/checkout/", mock.url)), "{location}");
    let checkout_id = location.rsplit('/').next().unwrap().to_owned();

    let checkout = mock.resource(&checkout_id).expect("the checkout exists on the mock");
    assert_eq!(checkout["metadata"]["user_id"], "1");
    // `_request` is the body the mock received.
    assert_eq!(checkout["_request"]["discounts"][0]["percentage"], "20", "{checkout}");
    assert!(
        checkout["redirectUrlSuccess"]
            .as_str()
            .unwrap()
            .starts_with("http://demo.test/account?email=ada%40example.test")
    );
    let customer = mock.resource(checkout["customerId"].as_str().unwrap()).unwrap();
    assert_eq!(customer["email"], "ada@example.test");

    // Not subscribed until Vatly confirms it with a webhook.
    account(&app).await.assert_see("not subscribed");

    let order_id = mock.pay_checkout(&checkout_id, "ada@example.test").await.unwrap();
    let events = deliver(&app, &mock).await;
    assert!(
        events.contains(&"order.paid".to_owned()) && events.contains(&"subscription.started".to_owned()),
        "{events:?}"
    );

    let page = account(&app).await;
    page.assert_see(">subscribed<").assert_see(">active<").assert_see("Cancel at period end");
    // €12.00 less 20% is €9.60, plus the mock's 21% VAT: €11.62.
    page.assert_see("€11.62 incl. VAT").assert_see("paid");

    // The invoice link fetches a fresh signed URL from Vatly, only for the user's own order.
    app.get(format!("/account/invoice?email=ada%40example.test&order={order_id}"))
        .await
        .assert_redirect_to(format!("{}/hosted/invoice/{order_id}", mock.url));
    app.get(format!("/account/invoice?email=eve%40example.test&order={order_id}")).await.assert_status(404);

    // Cancel: the API call answers, the webhook stores the end date, access continues.
    app.post("/account/cancel").form([("email", EMAIL)]).await.assert_redirect();
    assert_eq!(deliver(&app, &mock).await, ["subscription.canceled_with_grace_period"]);
    account(&app).await.assert_see(">subscribed<").assert_see("canceled, access until").assert_see("Resume");

    // Resume during the grace period.
    app.post("/account/resume").form([("email", EMAIL)]).await.assert_redirect();
    deliver(&app, &mock).await;
    account(&app).await.assert_see(">active<").assert_dont_see("canceled, access until");
}

#[tokio::test]
async fn invalid_forms_are_refused_before_any_api_call() {
    let mock = MockVatly::start().await;
    let plan = mock.add_plan("Pro", 1200, true);
    let app = application(&mock);
    app.command("migrate").await.assert_successful();
    let before = mock.requests().len();

    app.post("/subscribe")
        .form([("email", "not-an-email"), ("plan_id", plan.as_str())])
        .from("/")
        .await
        .assert_redirect_back_with_errors(&["email"]);
    assert_eq!(mock.requests().len(), before);
}

#[tokio::test]
async fn a_forged_webhook_changes_nothing() {
    let mock = MockVatly::start().await;
    let app = application(&mock);
    app.command("migrate").await.assert_successful();

    app.post("/webhooks/vatly")
        .header("content-type", "application/json")
        .header("Vatly-Signature", "t=1,v1=forged")
        .body(r#"{"eventName":"subscription.started"}"#)
        .await
        .assert_status(403);
    account(&app).await.assert_see("not subscribed");
}
