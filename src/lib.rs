//! A Laravel for Rust shop that sells subscriptions through Vatly.
//!
//! Everything Vatly-specific is three lines in [`configure`]: the provider, and a listener for
//! the package's events. The rest is a normal application: a `users` table, a page of plans,
//! a subscribe form, and an account page that reads the billing tables the webhooks fill.

use laravel::axum::extract::Query;
use laravel::axum::response::Html;
use laravel::event::Event;
use laravel::foundation::ApplicationBuilder;
use laravel::prelude::*;
use laravel::validation::Valid;
use laravel::{Application, db};
use serde::Deserialize;
use vatly_laravel::fluent::api::types::{CatalogueListParams, ProductStatus};
use vatly_laravel::{Billable, OrderCreated, SubscriptionCreated, Vatly, VatlyServiceProvider};

/// The demo's billable. Any type with a stable ID works.
pub struct User {
    pub id: i64,
    pub email: String,
}

impl Billable for User {
    fn billable_id(&self) -> String {
        self.id.to_string()
    }

    fn billable_email(&self) -> Option<String> {
        Some(self.email.clone())
    }
}

impl User {
    /// The user with this email, created on first sight. A real app signs users in instead.
    pub async fn for_email(email: &str) -> laravel::Result<Self> {
        let email = email.trim().to_lowercase();
        laravel::abort_unless(email.contains('@') && email.len() <= 191, 422)?;
        db::query!("INSERT INTO users (email) VALUES ({email}) ON CONFLICT (email) DO NOTHING").insert().await?;
        let row = db::query!("SELECT id FROM users WHERE email = {email}").select_one().await?.or_abort(500)?;
        Ok(Self { id: row.try_get("id")?, email })
    }
}

fn url_encode(text: &str) -> String {
    text.bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) {
                (b as char).to_string()
            } else {
                format!("%{b:02X}")
            }
        })
        .collect()
}

/// An absolute URL on `APP_URL`. Links handed to Vatly use the configured public URL, never the
/// request's `Host` header, which the client controls and which is the internal host behind a proxy.
fn public_url(path: &str) -> String {
    format!("{}{path}", laravel::config::config().app.url)
}

fn escape(text: &str) -> String {
    text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

fn page(title: &str, body: &str) -> Html<String> {
    Html(format!(
        r#"<!doctype html><html><head><meta charset=utf-8><title>{title}</title><style>
body{{font-family:system-ui;max-width:42rem;margin:2.5rem auto;padding:0 1rem;color:#111}}
.plan,.box{{border:1px solid #ddd;border-radius:12px;padding:1rem 1.25rem;margin:1rem 0}}
button{{background:#111;color:#fff;border:0;border-radius:8px;padding:.55rem 1rem;font-size:.95rem;cursor:pointer}}
input[type=email]{{padding:.45rem;width:16rem}} table{{border-collapse:collapse;width:100%}} td,th{{text-align:left;padding:.35rem .5rem;border-bottom:1px solid #eee}}
.ok{{color:#047857}} .muted{{color:#666}}</style></head><body><h1>{title}</h1>{body}</body></html>"#
    ))
}

async fn plans() -> laravel::Result<Html<String>> {
    let vatly = laravel::resolve::<Vatly>().await?;
    let plans = vatly.api().subscription_plans().list(&CatalogueListParams::default()).await?;
    let csrf = laravel::session::csrf_field()?;
    let cards: String = plans
        .data
        .iter()
        .filter(|plan| plan.status == ProductStatus::Active)
        .map(|plan| {
            format!(
                r#"<div class=plan><h2>{name}</h2><p>€{price} per {interval}, excl. VAT</p>
<form method=post action="/subscribe">{csrf}<input type=hidden name=plan_id value="{id}">
<input type=email name=email required placeholder="you@example.com">
<label><input type=checkbox name=launch_discount value=1 checked> 20% launch discount</label>
<p><button>Subscribe</button></p></form></div>"#,
                name = escape(&plan.name),
                price = escape(&plan.base_price.value),
                interval = plan.interval,
                id = escape(&plan.id),
            )
        })
        .collect();
    let mode = if vatly.is_testmode() { "test mode" } else { "live mode" };
    Ok(page(
        "Pick a plan",
        &format!("<p class=muted>Vatly {mode}. Prices exclude VAT; Vatly adds it for your country.</p>{cards}"),
    ))
}

#[laravel::input]
#[validate(anyone)]
struct Subscribe {
    #[validate(required, email, max_length(191))]
    email: String,
    #[validate(required, max_length(191))]
    plan_id: String,
    launch_discount: Option<String>,
}

/// Bind a Vatly customer to the user, build the checkout, and send the browser to Vatly.
async fn subscribe(Valid(form): Valid<Subscribe>) -> laravel::Result<Redirect> {
    let user = User::for_email(&form.email).await?;
    let email = url_encode(&user.email);

    let mut checkout = user
        .new_subscription(&form.plan_id)
        .await?
        .with_redirect_url_success(public_url(&format!("/account?email={email}&welcome=1")))
        .with_redirect_url_canceled(public_url("/"))
        .with_metadata("user_id", user.id);
    if form.launch_discount.is_some() {
        checkout = checkout.with_percentage_discount(20, Some("Launch discount"));
    }
    let checkout = checkout.create().await?;
    Ok(Redirect::to(checkout.links.checkout_url.href))
}

#[derive(Deserialize)]
struct Account {
    email: String,
    welcome: Option<String>,
}

/// What the webhooks stored for this user. Nothing here calls the API.
async fn account(Query(query): Query<Account>) -> laravel::Result<Html<String>> {
    let user = User::for_email(&query.email).await?;
    let csrf = laravel::session::csrf_field()?;
    let email = escape(&user.email);
    let welcome = if query.welcome.is_some() {
        "<p class=ok>Thanks! Vatly confirms the payment with a webhook; this page shows what it stored.</p>"
    } else {
        ""
    };

    let mut subscriptions = String::new();
    for s in user.subscriptions().await? {
        let state = if s.is_on_grace_period() {
            format!("canceled, access until {}", s.ends_at.map(|at| at.to_string()).unwrap_or_default())
        } else if s.is_active() {
            "active".into()
        } else {
            "ended".into()
        };
        let action = if s.is_on_grace_period() {
            "resume"
        } else if s.is_active() {
            "cancel"
        } else {
            ""
        };
        let button = if action.is_empty() {
            String::new()
        } else {
            format!(
                r#"<form method=post action="/account/{action}">{csrf}<input type=hidden name=email value="{email}"><button>{label}</button></form>"#,
                label = if action == "cancel" { "Cancel at period end" } else { "Resume" }
            )
        };
        subscriptions.push_str(&format!(
            "<tr><td>{}</td><td>× {}</td><td id=subscription-state>{state}</td><td>{button}</td></tr>",
            escape(&s.name),
            s.quantity
        ));
    }
    let mut orders = String::new();
    for o in user.orders().await? {
        orders.push_str(&format!(
            "<tr><td>{}</td><td>{}</td><td>€{}.{:02} incl. VAT</td><td>{}</td></tr>",
            // Vatly numbers the invoice just after `order.paid`, so a fresh order has no number yet.
            match &o.invoice_number {
                Some(number) => escape(number),
                None => format!(
                    r#"<a href="/account/invoice?email={}&order={}">View invoice</a>"#,
                    url_encode(&user.email),
                    url_encode(&o.vatly_id)
                ),
            },
            escape(&o.status),
            o.total / 100,
            o.total % 100,
            escape(o.payment_method.as_deref().unwrap_or("")),
        ));
    }
    let subscribed = user.subscribed(None).await?;
    Ok(page(
        "Your account",
        &format!(
            r#"{welcome}<p>{email} · <strong id=subscribed>{}</strong></p>
<div class=box><h2>Subscriptions</h2><table>{subscriptions}</table></div>
<div class=box><h2>Orders</h2><table><tr><th>Invoice</th><th>Status</th><th>Total</th><th>Paid with</th></tr>{orders}</table></div>
<p><a href="/">Plans</a></p>"#,
            if subscribed { "subscribed" } else { "not subscribed" }
        ),
    ))
}

#[laravel::input]
#[validate(anyone)]
struct AccountForm {
    #[validate(required, email)]
    email: String,
}

async fn cancel(Valid(form): Valid<AccountForm>) -> laravel::Result<Redirect> {
    let user = User::for_email(&form.email).await?;
    if let Some(subscription) = user.subscription().await? {
        // The `subscription.canceled_with_grace_period` webhook stores the end date.
        subscription.cancel().await?;
    }
    Ok(Redirect::to(format!("/account?email={}", url_encode(&user.email))))
}

async fn resume(Valid(form): Valid<AccountForm>) -> laravel::Result<Redirect> {
    let user = User::for_email(&form.email).await?;
    if let Some(subscription) = user.subscription().await? {
        subscription.resume().await?;
    }
    Ok(Redirect::to(format!("/account?email={}", url_encode(&user.email))))
}

#[derive(Deserialize)]
struct Invoice {
    email: String,
    order: String,
}

/// Fetch the order from Vatly and open its invoice. The link is signed and expires, so the app
/// asks for a fresh one instead of storing it.
async fn invoice(Query(query): Query<Invoice>) -> laravel::Result<Redirect> {
    let user = User::for_email(&query.email).await?;
    let owned = user.orders().await?.iter().any(|order| order.vatly_id == query.order);
    laravel::abort_unless(owned, 404)?;
    let vatly = laravel::resolve::<Vatly>().await?;
    let order = vatly.api().orders().get(&query.order).await?;
    Ok(Redirect::to(order.links.customer_invoice.href))
}

async fn order_created(event: Event<OrderCreated>) {
    tracing::info!(order = %event.order.vatly_id, user = ?event.order.host_customer_id, total = event.order.total, "Order stored; send a receipt here");
}

async fn subscription_created(event: Event<SubscriptionCreated>) {
    tracing::info!(subscription = %event.subscription.vatly_id, plan = %event.subscription.plan_id, "Subscription started; grant access here");
}

fn web(route: &mut Router) {
    route.get("/", plans);
    route.post("/subscribe", subscribe);
    route.get("/account", account);
    route.post("/account/cancel", cancel);
    route.post("/account/resume", resume);
    route.get("/account/invoice", invoice);
}

/// The application, before it runs. Tests build it with their own environment.
pub fn configure() -> ApplicationBuilder {
    Application::configure()
        .with_providers(|providers| {
            providers.add(VatlyServiceProvider);
        })
        .with_events(|events, _| {
            events.listen(order_created);
            events.listen(subscription_created);
        })
        .with_routing(|routing, _| {
            routing.web(web);
        })
        .with_migrations(db::migrations!("database/migrations"))
}
