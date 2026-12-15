mod normalize;
mod portal;

use std::{io::Read, sync::OnceLock, time::Duration};

use base64::{Engine, engine::general_purpose::STANDARD};
use regex_lite::Regex;
use reqwest::{blocking, header, redirect};
use roxmltree::Document;
use serde_json::{Map, Value, json};
use url::Url;

use crate::{
    error::{Error, Result, message},
    model::{Gradebook, Period},
};
use normalize::normalize_gradebook;
use portal::Portal;

pub const LOGIN_PAGE: &str = "/PXP2_Login_Student.aspx?regenerateSessionId=True";
const GRADE_PAGE: &str = "/PXP2_Gradebook.aspx?AGU=0";
const API: &str = "/api/v1/mobile/PXPWebServices/";
const MAX_BODY: u64 = 32 * 1024 * 1024;

pub fn district_origin(value: &str) -> Result<String> {
    let value = value.trim();
    let invalid = || message("Enter your district's HTTPS StudentVUE URL.");
    if value.is_empty()
        || value
            .chars()
            .any(|c| c.is_whitespace() || c.is_control() || c == '\\')
    {
        return Err(invalid());
    }
    let url = if value.contains("://") {
        Url::parse(value)
    } else {
        Url::parse(&format!("https://{value}"))
    }
    .map_err(|_| invalid())?;
    let host = url.host_str().ok_or_else(invalid)?;
    if url.scheme() != "https"
        || !url.username().is_empty()
        || url.password().is_some()
        || !host
            .as_bytes()
            .first()
            .is_some_and(u8::is_ascii_alphanumeric)
        || !host
            .as_bytes()
            .last()
            .is_some_and(u8::is_ascii_alphanumeric)
        || !host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-')
    {
        return Err(invalid());
    }
    Ok(url.origin().ascii_serialization())
}

pub struct Client {
    origin: String,
    http: blocking::Client,
}

struct Reply {
    status: u16,
    location: String,
    body: Vec<u8>,
}

impl Reply {
    fn object(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap_or(Value::Null)
    }

    fn text(&self) -> std::borrow::Cow<'_, str> {
        String::from_utf8_lossy(&self.body)
    }

    fn redirect(&self) -> bool {
        (300..400).contains(&self.status)
    }

    fn check(&self, login: bool) -> Result<()> {
        match self.status {
            200 => Ok(()),
            401 | 403 if login => Err(Error::Rejected),
            429 => Err(message(
                "StudentVUE rate-limited the request. Try again later.",
            )),
            status if status >= 500 => Err(message(format!(
                "StudentVUE is unavailable (HTTP {status}). Try again later."
            ))),
            status => Err(message(format!("StudentVUE returned HTTP {status}."))),
        }
    }
}

enum Backend {
    Json(String),
    Soap { username: String, password: String },
    Portal(Portal),
}

pub struct Session {
    client: Client,
    backend: Backend,
}

impl Session {
    pub fn method(&self) -> &'static str {
        match self.backend {
            Backend::Json(_) => "JSON",
            Backend::Soap { .. } => "SOAP",
            Backend::Portal(_) => "Portal",
        }
    }

    pub fn read(&mut self, period: Option<&Period>) -> Result<Gradebook> {
        match &mut self.backend {
            Backend::Json(token) => self.client.json_gradebook(token, period),
            Backend::Soap { username, password } => self.client.soap(username, password, period),
            Backend::Portal(portal) => portal.read(&self.client, period),
        }
    }
}

impl Client {
    pub fn new(origin: &str) -> Result<Self> {
        let http = blocking::Client::builder()
            .cookie_store(true)
            .redirect(redirect::Policy::none())
            .https_only(true)
            .connect_timeout(Duration::from_secs(12))
            .timeout(Duration::from_secs(20))
            .build()
            .map_err(|_| message("Could not start the StudentVUE HTTPS client."))?;
        Ok(Self {
            origin: district_origin(origin)?,
            http,
        })
    }

    fn request(&self, path: &str, body: Option<String>, headers: &[(&str, &str)]) -> Result<Reply> {
        if !path.starts_with('/') || path.starts_with("//") || path.contains('\\') {
            return Err(message("The district returned an invalid StudentVUE URL."));
        }
        let url = format!("{}{path}", self.origin);
        let mut request = match body {
            Some(body) => self.http.post(url).body(body),
            None => self.http.get(url),
        };
        for (name, value) in headers {
            request = request.header(*name, *value);
        }
        let response = request
            .send()
            .map_err(|_| message("Could not reach StudentVUE over HTTPS."))?;
        let status = response.status().as_u16();
        let location = response
            .headers()
            .get(header::LOCATION)
            .and_then(|value| value.to_str().ok())
            .unwrap_or_default()
            .to_owned();
        let mut body = Vec::new();
        response
            .take(MAX_BODY + 1)
            .read_to_end(&mut body)
            .map_err(|_| message("Could not read the StudentVUE response."))?;
        if body.len() as u64 > MAX_BODY {
            return Err(message(
                "StudentVUE returned a response that was too large.",
            ));
        }
        Ok(Reply {
            status,
            location,
            body,
        })
    }

    fn json_call(&self, method: &str, auth: &str, data: Value) -> Result<Reply> {
        self.request(
            &format!("{API}{method}"),
            Some(json!({"arguments":{"request":data.to_string()}}).to_string()),
            &[
                ("Content-Type", "application/json"),
                ("User-Agent", "ksoap"),
                ("AppNameOSAndVersion", "StudentVUE|Android|1.9.16"),
                ("Authorization", auth),
            ],
        )
    }

    fn json_login(&self, username: &str, password: &str) -> Result<String> {
        let credentials = STANDARD.encode(format!("{username}:{password}"));
        let login = self.json_call(
            "AttemptLogin",
            &format!("Basic {credentials}"),
            json!({"userID":null,"password":null,"userType":"Student"}),
        )?;
        let payload = login.object();
        let (code, details) = api_error(&payload);
        if portal_only(&code, &details) {
            return Err(Error::PortalOnly);
        }
        if matches!(login.status, 404 | 405 | 410 | 501) {
            return Err(Error::MethodUnavailable);
        }
        login.check(true)?;
        if let Some(token) = payload["access_token"].as_str().filter(|s| !s.is_empty()) {
            return Ok(token.into());
        }
        if credential_error(&code, &details) {
            return Err(Error::Rejected);
        }
        if payload.as_object().is_none_or(Map::is_empty)
            && login.text().trim_start().starts_with('<')
        {
            return Err(Error::MethodUnavailable);
        }
        Err(message(
            "StudentVUE did not complete API sign-in. Check the district portal for account prompts.",
        ))
    }

    fn json_gradebook(&self, token: &str, period: Option<&Period>) -> Result<Gradebook> {
        let reply = self.json_call(
            "Gradebook",
            &format!("Bearer {token}"),
            json!({"reportPeriod":period.map_or("", |p| p.request.as_str()),
                   "concurrentSchOrgYearGU":"","childIntID":0,"languageCode":"en"}),
        )?;
        let payload = reply.object();
        let (code, details) = api_error(&payload);
        if portal_only(&code, &details) {
            return Err(Error::PortalOnly);
        }
        reply.check(false)?;
        let data = &payload["data"];
        if data["traditionalGradebook"]["courses"].is_array() {
            return normalize_gradebook(&data["traditionalGradebook"], period);
        }
        if data["standardsGradebook"].is_object() {
            return Err(message(
                "The district uses standards-based reporting. Open the district portal to view it.",
            ));
        }
        if code == "2100" {
            return Err(message(
                "The district has disabled the gradebook for this school.",
            ));
        }
        Err(message("StudentVUE did not return a readable gradebook."))
    }

    fn soap(&self, username: &str, password: &str, period: Option<&Period>) -> Result<Gradebook> {
        let report_period = period
            .map(|p| format!("<ReportPeriod>{}</ReportPeriod>", xml_escape(&p.request)))
            .unwrap_or_default();
        let parameters = format!("<Parms><ChildIntID>0</ChildIntID>{report_period}</Parms>");
        let body = format!(
            r#"<soap:Envelope xmlns:soap="http://schemas.xmlsoap.org/soap/envelope/"><soap:Body><ProcessWebServiceRequest xmlns="http://edupoint.com/webservices/"><userID>{}</userID><password>{}</password><skipLoginLog>0</skipLoginLog><parent>0</parent><webServiceHandleName>PXPWebServices</webServiceHandleName><methodName>Gradebook</methodName><paramStr>{}</paramStr></ProcessWebServiceRequest></soap:Body></soap:Envelope>"#,
            xml_escape(username),
            xml_escape(password),
            xml_escape(&parameters),
        );
        let reply = self.request(
            "/Service/PXPCommunication.asmx",
            Some(body),
            &[
                ("Content-Type", "text/xml; charset=utf-8"),
                (
                    "SOAPAction",
                    "http://edupoint.com/webservices/ProcessWebServiceRequest",
                ),
            ],
        )?;
        if matches!(reply.status, 404 | 405 | 410 | 501) {
            return Err(Error::MethodUnavailable);
        }
        reply.check(true)?;
        parse_soap(&reply.text(), period)
    }

    pub fn open(
        self,
        username: &str,
        password: &str,
        preferred: &str,
        period: Option<&Period>,
    ) -> Result<(Gradebook, Session)> {
        if period.map_or(preferred != "Portal", |p| p.source == "API") {
            let json = self.json_login(username, password).and_then(|token| {
                self.json_gradebook(&token, period)
                    .map(|book| (book, Backend::Json(token)))
            });
            match json {
                Ok((book, backend)) => {
                    return Ok((
                        book,
                        Session {
                            client: self,
                            backend,
                        },
                    ));
                }
                Err(Error::MethodUnavailable) => match self.soap(username, password, period) {
                    Ok(book) => {
                        let backend = Backend::Soap {
                            username: username.into(),
                            password: password.into(),
                        };
                        return Ok((
                            book,
                            Session {
                                client: self,
                                backend,
                            },
                        ));
                    }
                    Err(Error::MethodUnavailable | Error::PortalOnly) => {}
                    Err(error) => return Err(error),
                },
                Err(Error::PortalOnly) => {}
                Err(error) => return Err(error),
            }
        }
        if period.is_some_and(|p| p.source != "Portal") {
            return Err(Error::PeriodUnavailable);
        }
        let mut portal = Portal::login(&self, username, password)?;
        let book = portal.read(&self, period)?;
        Ok((
            book,
            Session {
                client: self,
                backend: Backend::Portal(portal),
            },
        ))
    }
}

fn parse_soap(body: &str, period: Option<&Period>) -> Result<Gradebook> {
    let unreadable = || message("StudentVUE returned an unreadable SOAP response.");
    let envelope = Document::parse(body).map_err(|_| unreadable())?;
    let inner = envelope
        .descendants()
        .find(|n| n.has_tag_name("ProcessWebServiceRequestResult"))
        .and_then(|n| n.text())
        .ok_or_else(unreadable)?;
    let document = Document::parse(inner).map_err(|_| unreadable())?;
    let root = document.root_element();
    if root.tag_name().name().eq_ignore_ascii_case("Gradebook") {
        return normalize_gradebook(&xml_object(root), period);
    }
    let details = root.attribute("ERROR_MESSAGE").unwrap_or_default();
    if portal_only("", details) {
        return Err(Error::PortalOnly);
    }
    if credential_error("", details) {
        return Err(Error::Rejected);
    }
    Err(message("The district's legacy API did not return grades."))
}

fn xml_escape(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

fn xml_object(node: roxmltree::Node<'_, '_>) -> Value {
    let mut result = Map::new();
    for attr in node.attributes() {
        result.insert(attr.name().into(), Value::String(attr.value().into()));
    }
    for child in node.children().filter(roxmltree::Node::is_element) {
        if let Value::Array(items) = result
            .entry(child.tag_name().name())
            .or_insert_with(|| Value::Array(Vec::new()))
        {
            items.push(xml_object(child));
        }
    }
    Value::Object(result)
}

pub(super) fn list(value: &Value) -> impl Iterator<Item = &Value> {
    value
        .as_array()
        .into_iter()
        .flatten()
        .filter(|v| v.is_object())
}

pub(super) fn text(value: &Value) -> String {
    match value {
        Value::String(value) => value.clone(),
        Value::Number(value) => value.to_string(),
        _ => String::new(),
    }
}

pub(super) fn first_text(values: &[&Value]) -> String {
    values
        .iter()
        .map(|v| text(v))
        .find(|s| !s.is_empty())
        .unwrap_or_default()
}

pub(super) fn numeric(value: &Value) -> Option<f64> {
    value
        .as_f64()
        .or_else(|| parse_number(value.as_str()?))
        .filter(|value| value.is_finite())
}

pub fn parse_number(value: &str) -> Option<f64> {
    let value = value.trim().trim_end_matches('%').replace(',', "");
    value.parse::<f64>().ok().filter(|value| value.is_finite())
}

pub(super) fn fields(value: &Value) -> Value {
    Value::Object(
        value
            .as_object()
            .into_iter()
            .flatten()
            .map(|(key, item)| (key.to_ascii_lowercase(), item.clone()))
            .collect(),
    )
}

fn api_error(payload: &Value) -> (String, String) {
    let error = &payload["error"];
    (
        text(&error["code"]),
        first_text(&[&error["message"], error]),
    )
}

fn portal_only(code: &str, details: &str) -> bool {
    code.to_ascii_uppercase().contains("UPD5304")
        || details.to_ascii_uppercase().contains("UPD5304")
}

fn credential_error(code: &str, details: &str) -> bool {
    static PATTERN: OnceLock<Regex> = OnceLock::new();
    matches!(code, "401" | "403") || PATTERN.get_or_init(|| Regex::new(
        r"(?i)invalid (user|login|credentials|password)|incorrect (user|password|credentials)|(user ?name|password) (is )?(invalid|incorrect)|login failed|authentication failed|log(?:in|on) failure|(?:user ?name|password).*(?:not correct|not valid|does not match)|account.*(?:locked|disabled)"
    ).expect("valid credential error regex")).is_match(details)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_https_origins_and_forbids_userinfo() {
        assert_eq!(
            district_origin("school.example/GradeBook").unwrap(),
            "https://school.example"
        );
        for value in [
            "",
            "http://school.example",
            "https://student@school.example",
            "https://school.example\\evil",
            "https://[::1]",
        ] {
            assert!(district_origin(value).is_err());
        }
    }

    #[test]
    fn parses_a_legacy_soap_gradebook() {
        let payload = r#"<Envelope><ProcessWebServiceRequestResult>&lt;Gradebook&gt;&lt;ReportingPeriod GradePeriod="Q1"/&gt;&lt;Courses&gt;&lt;Course Title="Physics"&gt;&lt;Marks&gt;&lt;Mark CalculatedScoreString="B" CalculatedScoreRaw="88"/&gt;&lt;/Marks&gt;&lt;/Course&gt;&lt;/Courses&gt;&lt;/Gradebook&gt;</ProcessWebServiceRequestResult></Envelope>"#;
        let book = parse_soap(payload, None).unwrap();
        assert_eq!(book.period, "Q1");
        assert_eq!(book.courses[0].title, "Physics");
        assert_eq!(book.courses[0].percent, Some(88.));
        assert_eq!(xml_escape("a<b"), "a&lt;b");
    }
}
