use clrinf_core::auth::Claims;
use clrinf_core::authz::{
    AuthorizationService, AuthzDecision, CedarPolicyRule, MultiTenantCedarAuthorizer,
    OperationClaim,
};

#[tokio::test]
async fn test_multi_tenant_cedar_permits_matching_role_and_tenant() {
    let authorizer = MultiTenantCedarAuthorizer::default().with_rule(CedarPolicyRule {
        effect_permit: true,
        principal_role: Some("PricingOfficer".into()),
        action: Some("update_price".into()),
        resource_type: Some("product".into()),
        require_tenant_match: true,
    });

    let claims = Claims {
        sub: "user-1".into(),
        tenant_id: "tenant-a".into(),
        roles: vec!["PricingOfficer".into()],
        exp: 9999999999,
        iat: 1000000000,
    };

    let op = OperationClaim::with_tenant("product", "update_price", "tenant-a");
    let result = authorizer.authorize(&claims, &[op]).await.unwrap();

    assert!(result.is_allowed());
}

#[tokio::test]
async fn test_multi_tenant_isolation_violation_denied_by_default() {
    let authorizer = MultiTenantCedarAuthorizer::default().with_rule(CedarPolicyRule {
        effect_permit: true,
        principal_role: Some("PricingOfficer".into()),
        action: Some("update_price".into()),
        resource_type: Some("product".into()),
        require_tenant_match: true,
    });

    let claims = Claims {
        sub: "user-1".into(),
        tenant_id: "tenant-a".into(),
        roles: vec!["PricingOfficer".into()],
        exp: 9999999999,
        iat: 1000000000,
    };

    // User is in tenant-a, but resource is in tenant-b!
    let op = OperationClaim::with_tenant("product", "update_price", "tenant-b");
    let result = authorizer.authorize(&claims, &[op]).await.unwrap();

    match result {
        AuthzDecision::Deny {
            is_tenant_violation,
            reason,
        } => {
            assert!(is_tenant_violation);
            assert!(reason.contains("Tenant isolation violation"));
        }
        _ => panic!("Expected tenant isolation violation deny"),
    }
}

#[tokio::test]
async fn test_platform_admin_bypasses_tenant_isolation() {
    let authorizer = MultiTenantCedarAuthorizer::default();

    let claims = Claims {
        sub: "super-admin".into(),
        tenant_id: "system".into(),
        roles: vec!["PlatformAdmin".into()],
        exp: 9999999999,
        iat: 1000000000,
    };

    let op = OperationClaim::with_tenant("product", "update_price", "tenant-b");
    let result = authorizer.authorize(&claims, &[op]).await.unwrap();

    assert!(result.is_allowed());
}

#[tokio::test]
async fn test_cedar_explicit_forbid_overrides_permit() {
    let authorizer = MultiTenantCedarAuthorizer::default()
        .with_rule(CedarPolicyRule {
            effect_permit: true,
            principal_role: Some("PricingOfficer".into()),
            action: Some("update_price".into()),
            resource_type: Some("product".into()),
            require_tenant_match: true,
        })
        .with_rule(CedarPolicyRule {
            effect_permit: false, // Forbid
            principal_role: Some("Suspended".into()),
            action: Some("*".into()),
            resource_type: Some("*".into()),
            require_tenant_match: false,
        });

    let claims = Claims {
        sub: "user-suspended".into(),
        tenant_id: "tenant-a".into(),
        roles: vec!["PricingOfficer".into(), "Suspended".into()],
        exp: 9999999999,
        iat: 1000000000,
    };

    let op = OperationClaim::with_tenant("product", "update_price", "tenant-a");
    let result = authorizer.authorize(&claims, &[op]).await.unwrap();

    match result {
        AuthzDecision::Deny { reason, .. } => {
            assert!(reason.contains("Explicit Cedar FORBID triggered"));
        }
        _ => panic!("Expected explicit forbid deny"),
    }
}

#[tokio::test]
async fn test_platform_admin_cannot_bypass_explicit_forbid() {
    let authorizer = MultiTenantCedarAuthorizer::default().with_rule(CedarPolicyRule {
        effect_permit: false,
        principal_role: Some("Suspended".into()),
        action: Some("*".into()),
        resource_type: Some("*".into()),
        require_tenant_match: false,
    });

    let claims = Claims {
        sub: "super-admin-suspended".into(),
        tenant_id: "system".into(),
        roles: vec!["PlatformAdmin".into(), "Suspended".into()],
        exp: 9999999999,
        iat: 1000000000,
    };

    let op = OperationClaim::with_tenant("product", "delete", "tenant-b");
    let result = authorizer.authorize(&claims, &[op]).await.unwrap();

    match result {
        AuthzDecision::Deny { reason, .. } => {
            assert!(reason.contains("Explicit Cedar FORBID triggered"));
        }
        _ => panic!("Expected explicit forbid deny even for PlatformAdmin"),
    }
}

#[tokio::test]
async fn test_require_tenant_match_enforced_on_permit_rule() {
    let authorizer = MultiTenantCedarAuthorizer::default().with_rule(CedarPolicyRule {
        effect_permit: true,
        principal_role: Some("PricingOfficer".into()),
        action: Some("update_price".into()),
        resource_type: Some("product".into()),
        require_tenant_match: true,
    });

    let claims = Claims {
        sub: "user-1".into(),
        tenant_id: "tenant-a".into(),
        roles: vec!["PricingOfficer".into()],
        exp: 9999999999,
        iat: 1000000000,
    };

    // Missing resource_tenant_id must fail when rule has require_tenant_match = true
    let untagged = OperationClaim::new("product", "update_price");
    let untagged_res = authorizer.authorize(&claims, &[untagged]).await.unwrap();
    assert!(!untagged_res.is_allowed());

    // Cross-tenant must fail
    let cross = OperationClaim::with_tenant("product", "update_price", "tenant-b");
    let cross_res = authorizer.authorize(&claims, &[cross]).await.unwrap();
    assert!(!cross_res.is_allowed());

    // Matching tenant must succeed
    let matched = OperationClaim::with_tenant("product", "update_price", "tenant-a");
    let matched_res = authorizer.authorize(&claims, &[matched]).await.unwrap();
    assert!(matched_res.is_allowed());
}
