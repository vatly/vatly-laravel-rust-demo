use laravel::db::AnyTransaction;

// The demo's own billable: Vatly's tables arrive with the package's migrations.
pub async fn migrate(tx: &mut AnyTransaction<'_>) -> laravel::Result<()> {
    tx.query("CREATE TABLE users (id INTEGER PRIMARY KEY AUTOINCREMENT, email VARCHAR(191) NOT NULL UNIQUE, name VARCHAR(191) NULL)")
        .statement()
        .await?;
    Ok(())
}
