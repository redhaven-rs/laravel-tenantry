use laravel::db::AnyTransaction;

pub async fn migrate(_tx: &mut AnyTransaction<'_>) -> laravel::Result<()> {
    let tenant: laravel_tenantry::TenantId = laravel_tenantry::id()?;

    laravel_tenantry::tenants::delete(tenant).await
}
