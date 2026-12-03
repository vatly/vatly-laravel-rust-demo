# Vatly × Laravel for Rust demo

A small [Laravel for Rust](https://docs.rs/laravel-rust) application that sells subscriptions through [Vatly](https://vatly.com), using the [`vatly-laravel-rust`](https://github.com/vatly/vatly-rust/tree/main/crates/vatly-laravel-rust) crate. It shows the whole loop: plans page → hosted checkout with a launch discount → signed webhooks → an account page read from local billing tables → cancel with a grace period → resume.

> The Vatly Rust crates are alpha. Their API may change before a stable release.

| Plans | Checkout (mock) | Account after the webhooks |
|---|---|---|
| ![Plans](docs/plans.png) | ![Checkout](docs/checkout.png) | ![Account](docs/account.png) |

## Run it

You need Rust 1.99 or newer. `vatly-laravel-rust` comes from crates.io; the unpublished API mock comes from [`vatly/vatly-rust`](https://github.com/vatly/vatly-rust).

### Against the local mock (no account needed)

The mock in `vatly-rust` implements the API from Vatly's OpenAPI spec, hosts a checkout page with a "Pay with test card" button, and sends signed webhooks.

```sh
# Terminal 1: the mock, on 127.0.0.1:8787, with plans Starter and Pro and an ebook.
cargo install --git https://github.com/vatly/vatly-rust vatly-mock
VATLY_MOCK_WEBHOOK_URL=http://127.0.0.1:8000/webhooks/vatly \
VATLY_MOCK_WEBHOOK_SECRET=whsec_demo_local \
vatly-mock

# Terminal 2: the app.
cp .env.example .env
# In .env: VATLY_KEY=test_demo_key_abcdefghijklmnop, VATLY_WEBHOOK_SECRET=whsec_demo_local,
# and uncomment VATLY_API_URL=http://127.0.0.1:8787
cargo run -- key:generate
cargo run -- migrate
cargo run -- serve --port 8000
```

Open http://127.0.0.1:8000, pick a plan, pay on the mock's checkout, and the account page shows the subscription and the paid order.

### Against Vatly's test environment

Put a `test_` API key from your Vatly dashboard in `VATLY_KEY` and leave `VATLY_API_URL` commented out. The plans page lists your test-mode plans and Subscribe sends you to Vatly's hosted checkout. For the account page to fill, Vatly must reach `/webhooks/vatly`: expose the app with a tunnel, add the URL as a webhook endpoint in the dashboard, and put its signing secret in `VATLY_WEBHOOK_SECRET`.

## How it was built

Everything Vatly-specific is in [`src/lib.rs`](src/lib.rs) and fits in four steps.

**1. Add the crate.** `vatly-laravel-rust` (imported as `vatly_laravel`) with the same database feature as the app:

```toml
laravel = { package = "laravel-rust", version = "0.1.1", default-features = false, features = ["database-sqlite"] }
vatly-laravel-rust = { version = "=0.1.0-alpha.1", features = ["database-sqlite"] }
```

Name the exact alpha: Cargo never picks a pre-release for `"*"` or `"0.1"`, so those find no version, and `=` keeps a later, possibly breaking alpha out.

**2. Register the provider.** One line in the application builder:

```rust
Application::configure()
    .with_providers(|providers| { providers.add(VatlyServiceProvider); })
```

`VatlyServiceProvider` reads `VATLY_KEY`, `VATLY_WEBHOOK_SECRET`, `VATLY_API_URL` and the optional `VATLY_REDIRECT_URL_*` variables, registers a shared `Vatly` service, adds its migrations (customers, subscriptions, orders, order lines, refunds, chargebacks, webhook calls) to `migrate`, mounts `POST /webhooks/vatly`, and schedules a daily prune of old webhook calls. The webhook route verifies the `Vatly-Signature` header, refuses deliveries from the wrong mode, stores what they carry, and answers 201, 403 or 503 as documented in the crate.

**3. Make the user billable.** The demo's `User` implements `Billable` with a stable ID and an email. That gives it the same methods as Laravel Cashier-style packages:

```rust
let checkout = user.new_subscription(&plan_id).await?
    .with_redirect_url_success(public_url("/account?..."))  // APP_URL, never the Host header
    .with_metadata("user_id", user.id)
    .with_percentage_discount(20, Some("Launch discount"))
    .create().await?;
Ok(Redirect::to(checkout.links.checkout_url.href))
```

and `user.subscribed(None)`, `user.subscription()`, `user.subscriptions()`, `user.orders()`, plus `subscription.cancel()` and `subscription.resume()`. The first checkout creates the Vatly customer and remembers it in `vatly_customers`.

**4. Listen to the events.** The provider fires `WebhookReceived` for every verified delivery, and `OrderCreated` / `SubscriptionCreated` once the matching rows are stored. The demo logs them; a real app sends receipts or grants access there:

```rust
.with_events(|events, _| {
    events.listen(order_created);
    events.listen(subscription_created);
})
```

The account page never calls the API: it reads only the tables the webhooks fill. That is the point of the integration — the app's view of billing is local, consistent and replayable, and Vatly stays the source of truth.

## Tests

`cargo test` runs [`tests/flow.rs`](tests/flow.rs) without a server or network:

- The app is built from the same `configure()` as `main.rs`, with SQLite in memory and `VATLY_API_URL` pointing at an in-process mock.
- The mock is told to queue its signed webhooks (`queue_webhooks`) instead of sending them; the test posts each one through the app's router, exactly as Vatly would.
- One test walks the whole purchase: plans page, subscribe (checking the discount and metadata the mock received), not subscribed before the webhook, pay, `order.paid` and `subscription.started` delivered, the account page showing €11.62 incl. VAT (€12.00 less 20%, plus 21% VAT), cancel with a grace period, then resume.
- Two more check that an invalid form never reaches the API and that a forged webhook is refused with 403 and changes nothing.

The crates' own suites in `vatly-rust` cover the API client, webhook verification, the fluent layer and the provider in more depth, including a suite against Vatly's test environment.

## License

MIT
