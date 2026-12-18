use super::*;
use axum::{
    extract::Request,
    middleware::Next,
    response::{Html, Redirect, Response},
    Form,
};
use base64::{engine::general_purpose::STANDARD, Engine};
use jsonwebtoken::{decode, encode, Algorithm, DecodingKey, EncodingKey, Header, Validation};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, sync::Arc};
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Account {
    hash: String,
    #[serde(default)]
    admin: bool,
}
#[derive(Deserialize)]
struct Credentials {
    username: String,
    password: String,
}
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Claims {
    user_id: String,
    user_role: Vec<String>,
    iat: u64,
    exp: u64,
}
struct Login {
    users: BTreeMap<String, Account>,
    secret: String,
    algorithm: Algorithm,
    permits: Arc<tokio::sync::Semaphore>,
    secure: bool,
}
#[derive(Clone, Copy)]
pub(crate) struct Admin;
impl Login {
    fn new(accounts: &str, key: &str, secure: bool) -> anyhow::Result<Self> {
        let users: BTreeMap<String, Account> = serde_json::from_str(accounts)
            .map_err(|_| anyhow::anyhow!("invalid PINPOINT_LOGIN_USERS"))?;
        anyhow::ensure!(
            !users.is_empty()
                && users.iter().all(
                    |(name, a)| !name.is_empty() && a.hash.parse::<bcrypt::HashParts>().is_ok()
                ),
            "login requires named bcrypt accounts"
        );
        anyhow::ensure!(
            key.len() >= 32,
            "PINPOINT_JWT_SECRET must contain 32 or more bytes"
        );
        let secret = STANDARD.encode(key);
        let algorithm = match secret.len() {
            64.. => Algorithm::HS512,
            48.. => Algorithm::HS384,
            _ => Algorithm::HS256,
        };
        Ok(Self {
            users,
            secret,
            algorithm,
            permits: Arc::new(tokio::sync::Semaphore::new(2)),
            secure,
        })
    }
    fn authorize(&self, cookie: &str) -> Option<bool> {
        let token = cookie
            .split(';')
            .find_map(|v| v.trim().strip_prefix("pinpointJwt="))?;
        let mut validation = Validation::new(self.algorithm);
        validation.leeway = 0;
        let claims = decode::<Claims>(
            token,
            &DecodingKey::from_secret(self.secret.as_bytes()),
            &validation,
        )
        .ok()?
        .claims;
        let account = self.users.get(&claims.user_id)?;
        Some(account.admin && claims.user_role.iter().any(|r| r == "ROLE_ADMIN"))
    }
    fn redirect(&self, token: &str, max_age: u64) -> Response {
        let mut response =
            Redirect::to(if token.is_empty() { "/login" } else { "/" }).into_response();
        let secure = if self.secure { "; Secure" } else { "" };
        response.headers_mut().insert(
            header::SET_COOKIE,
            format!(
                "pinpointJwt={token}; Path=/; HttpOnly; SameSite=Lax; Max-Age={max_age}{secure}"
            )
            .parse()
            .unwrap(),
        );
        response
    }
}
async fn sign_in(
    State(auth): State<Arc<Login>>,
    Form(input): Form<Credentials>,
) -> Result<Response, StatusCode> {
    let permit = auth
        .permits
        .clone()
        .try_acquire_owned()
        .map_err(|_| StatusCode::TOO_MANY_REQUESTS)?;
    let user = auth.users.get(&input.username);
    let hash = user
        .unwrap_or_else(|| auth.users.values().next().unwrap())
        .hash
        .clone();
    let valid = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        input.password.len() <= 72 && bcrypt::verify(input.password, &hash).unwrap_or(false)
    })
    .await
    .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    let Some(account) = user.filter(|_| valid) else {
        return Ok(Redirect::to("/login?error").into_response());
    };
    let iat = jsonwebtoken::get_current_timestamp();
    let claims = Claims {
        user_id: input.username,
        user_role: vec![if account.admin {
            "ROLE_ADMIN"
        } else {
            "ROLE_USER"
        }
        .into()],
        iat,
        exp: iat + 3600,
    };
    let token = encode(
        &Header::new(auth.algorithm),
        &claims,
        &EncodingKey::from_secret(auth.secret.as_bytes()),
    )
    .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    Ok(auth.redirect(&token, 3600))
}
async fn guard(State(auth): State<Arc<Login>>, mut req: Request, next: Next) -> Response {
    let path = req.uri().path();
    if path.starts_with("/api-public/") {
        return next.run(req).await;
    }
    let role = req
        .headers()
        .get(header::COOKIE)
        .and_then(|s| s.to_str().ok())
        .and_then(|s| auth.authorize(s));
    match role {
        None if path.starts_with("/api/") => StatusCode::UNAUTHORIZED.into_response(),
        None => Redirect::to("/login").into_response(),
        Some(false) if path.starts_with("/api/admin/") => StatusCode::FORBIDDEN.into_response(),
        Some(admin) => {
            if admin {
                req.extensions_mut().insert(Admin);
            }
            next.run(req).await
        }
    }
}
fn protect(app: Router<Db>, auth: Arc<Login>) -> Router<Db> {
    let login=Router::new()
        .route("/login",get(||async{Html(r#"<!doctype html><html lang="en"><meta charset="utf-8"><title>Pinpoint login</title><main><h1>Pinpoint</h1><form method="post"><label>Username <input autocomplete="username" required name="username"></label><label>Password <input type="password" autocomplete="current-password" required name="password"></label><button>Sign in</button></form></main></html>"#)}).post(sign_in))
        .route("/logout",axum::routing::post(|State(auth):State<Arc<Login>>|async move{auth.redirect("",0)}))
        .with_state(auth.clone());
    app.layer(axum::middleware::from_fn_with_state(auth, guard))
        .merge(login)
        .layer(axum::middleware::from_fn(api_errors))
}
pub(crate) fn configured(app: Router<Db>) -> anyhow::Result<Router<Db>> {
    let Some(accounts) = std::env::var_os("PINPOINT_LOGIN_USERS") else {
        return Ok(app);
    };
    let auth = Login::new(
        accounts
            .to_str()
            .ok_or_else(|| anyhow::anyhow!("login config must be UTF-8"))?,
        &std::env::var("PINPOINT_JWT_SECRET")?,
        std::env::var("WEB_SECURITY_AUTH_JWT_COOKIE_SECURE").as_deref() == Ok("true"),
    )?;
    Ok(protect(app, Arc::new(auth)))
}
#[cfg(test)]
#[tokio::test]
async fn cookie_roles() {
    use axum::body::Body;
    use tower::ServiceExt;
    let dir = tempfile::tempdir().unwrap();
    let db = Db::open(dir.path().join("accounts.db")).unwrap();
    let hash = bcrypt::hash("example", 4).unwrap();
    let accounts = serde_json::json!({"viewer":{"hash":hash},"manager":{"hash":hash,"admin":true}});
    let auth = Arc::new(Login::new(&accounts.to_string(), &"x".repeat(32), true).unwrap());
    let app = protect(super::router(), auth.clone()).with_state(db);
    let expired = encode(
        &Header::new(auth.algorithm),
        &Claims {
            user_id: "manager".into(),
            user_role: vec!["ROLE_ADMIN".into()],
            iat: 1,
            exp: 2,
        },
        &EncodingKey::from_secret(auth.secret.as_bytes()),
    )
    .unwrap();
    assert!(auth.authorize(&format!("pinpointJwt={expired}")).is_none());
    for path in [
        "/api/applications",
        "/api/admin/agentIdMap",
        "/api/admin/agents",
    ] {
        let res = app
            .clone()
            .oneshot(
                axum::http::Request::builder()
                    .uri(path)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::UNAUTHORIZED);
    }
    let login = axum::http::Request::post("/login")
        .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
        .body(Body::from("username=manager&password=invalid"))
        .unwrap();
    let res = app.clone().oneshot(login).await.unwrap();
    assert_eq!(res.headers()[header::LOCATION], "/login?error");
    assert!(res.headers().get(header::SET_COOKIE).is_none());
    for (name, admin) in [("viewer", false), ("manager", true)] {
        let login = axum::http::Request::post("/login")
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
            .body(Body::from(format!("username={name}&password=example")))
            .unwrap();
        let res = app.clone().oneshot(login).await.unwrap();
        let cookie = res.headers()[header::SET_COOKIE].to_str().unwrap();
        assert!(cookie.contains("HttpOnly") && cookie.contains("Secure"));
        assert_eq!(auth.authorize(cookie), Some(admin));
        assert!(auth
            .authorize(&cookie.replace("pinpointJwt=", "pinpointJwt=x"))
            .is_none());
        let query = axum::http::Request::get("/api/admin/agentIdMap")
            .header(header::COOKIE, cookie)
            .body(Body::empty())
            .unwrap();
        assert_eq!(
            app.clone().oneshot(query).await.unwrap().status(),
            if admin {
                StatusCode::OK
            } else {
                StatusCode::FORBIDDEN
            }
        );
        for path in [
            "/api/admin/agents?applicationName=Disposable&agentId=a&serviceTypeName=JAVA",
            "/api/admin/applications?applicationName=Disposable&serviceTypeName=JAVA",
        ] {
            for cross_site in [true, false] {
                let mut request = axum::http::Request::delete(path)
                    .header(header::COOKIE, cookie)
                    .header(header::HOST, "localhost");
                if cross_site {
                    request = request.header(header::ORIGIN, "https://other.invalid");
                }
                let res = app
                    .clone()
                    .oneshot(request.body(Body::empty()).unwrap())
                    .await
                    .unwrap();
                assert_eq!(
                    res.status(),
                    if admin && !cross_site {
                        StatusCode::OK
                    } else {
                        StatusCode::FORBIDDEN
                    }
                );
            }
        }
        let logout = axum::http::Request::post("/logout")
            .header(header::COOKIE, cookie)
            .body(Body::empty())
            .unwrap();
        let res = app.clone().oneshot(logout).await.unwrap();
        assert!(res.headers()[header::SET_COOKIE]
            .to_str()
            .unwrap()
            .contains("Max-Age=0"));
    }
}
