//! Construct the immutable part of all HTTP policies at publication time.
//! A route stores only positions. Even a large ACL attached to many routes
//! exists once per snapshot, and the same chain is used on both directions.
use super::{Config, Policy, Route, consumer::Credentials, cors};
use crate::acl::Acl;
use axum::http::{HeaderMap, HeaderName, HeaderValue, StatusCode, header};
use std::collections::{BTreeMap, HashMap};

struct Edits {
    set: Vec<(HeaderName, HeaderValue)>,
    remove: Vec<HeaderName>,
}
impl Edits {
    fn new(set: &BTreeMap<String, String>, remove: &[String]) -> Option<Self> {
        let set = set
            .iter()
            .map(|(name, value)| {
                Some((
                    HeaderName::from_bytes(name.as_bytes()).ok()?,
                    HeaderValue::from_str(value).ok()?,
                ))
            })
            .collect::<Option<Vec<_>>>()?;
        let remove = remove
            .iter()
            .map(|s| HeaderName::from_bytes(s.as_bytes()).ok())
            .collect::<Option<Vec<_>>>()?;
        Some(Self { set, remove })
    }
    fn apply(&self, headers: &mut HeaderMap) -> Result<(), StatusCode> {
        for key in &self.remove {
            headers.remove(key);
        }
        for (key, value) in &self.set {
            // An inbound Connection nomination cannot erase a mandatory header.
            for entry in headers.get_all(header::CONNECTION) {
                let tokens = entry.to_str().map_err(|_| StatusCode::BAD_REQUEST)?;
                if tokens
                    .split(',')
                    .any(|t| t.trim().eq_ignore_ascii_case(key.as_str()))
                {
                    return Err(StatusCode::BAD_REQUEST);
                }
            }
            headers
                .try_insert(key.clone(), value.clone())
                .map_err(|_| StatusCode::REQUEST_HEADER_FIELDS_TOO_LARGE)?;
        }
        Ok(())
    }
}

struct Rule {
    acl: Acl,
    credentials: Credentials,
    request: Edits,
    response: Edits,
}
impl Rule {
    fn new(policy: &Policy) -> Option<Self> {
        Some(Self {
            acl: Acl::from_rules(&policy.allow_ips, &policy.deny_ips)?,
            credentials: Credentials::load(policy, |name| std::env::var(name).ok()),
            request: Edits::new(&policy.request_headers, &policy.remove_request_headers)?,
            response: Edits::new(&policy.response_headers, &policy.remove_response_headers)?,
        })
    }
}

#[derive(Default)]
struct Plan {
    steps: Box<[usize]>,
    cors: Option<usize>,
    key: Option<usize>,
    plugin: Option<usize>,
    limit: Option<usize>,
    limited: bool,
}

#[derive(Default)]
pub(crate) struct Table {
    rules: Vec<Rule>,
    plans: HashMap<String, Plan>,
    empty: Plan,
}

impl Table {
    pub(crate) fn new(cfg: &Config) -> Self {
        if cfg.policies.is_empty() {
            return Self::default();
        }
        // Real snapshots have already passed validate(). Do not partially
        // populate the table for an invalid candidate in isolated callers.
        let Some(rules) = cfg
            .policies
            .iter()
            .map(Rule::new)
            .collect::<Option<Vec<_>>>()
        else {
            return Self::default();
        };
        let ids: HashMap<_, _> = cfg
            .policies
            .iter()
            .enumerate()
            .map(|(i, p)| (p.id.as_str(), i))
            .collect();
        let mut plans = HashMap::new();
        for route in cfg.routes.iter().filter(|r| !r.policy_ids.is_empty()) {
            let Some(steps) = route
                .policy_ids
                .iter()
                .map(|k| ids.get(k.as_str()).copied())
                .collect::<Option<Box<[_]>>>()
            else {
                continue;
            };
            let mut plan = Plan {
                steps,
                ..Plan::default()
            };
            for &pos in &plan.steps {
                let p = &cfg.policies[pos];
                if cors::enabled(p) {
                    plan.cors.get_or_insert(pos);
                }
                if !p.api_key_env.is_empty() || !p.consumers.is_empty() {
                    plan.key.get_or_insert(pos);
                }
                if p.plugin.is_some() {
                    plan.plugin = Some(pos);
                }
                if p.max_body_bytes > 0 {
                    plan.limit = Some(plan.limit.unwrap_or(usize::MAX).min(p.max_body_bytes));
                }
                plan.limited |= p.rate_per_second > 0;
            }
            plans.insert(route.id.clone(), plan);
        }
        Self {
            rules,
            plans,
            empty: Plan::default(),
        }
    }

    pub(crate) fn chain<'a>(&'a self, cfg: &'a Config, route: &Route) -> Option<Chain<'a>> {
        let plan = if route.policy_ids.is_empty() {
            &self.empty
        } else {
            self.plans.get(&route.id)?
        };
        Some(Chain {
            rules: &self.rules,
            specs: &cfg.policies,
            plan,
        })
    }
}

#[derive(Clone, Copy)]
pub(crate) struct Chain<'a> {
    rules: &'a [Rule],
    specs: &'a [Policy],
    plan: &'a Plan,
}
impl<'a> Chain<'a> {
    pub(super) fn empty(self) -> bool {
        self.plan.steps.is_empty()
    }
    pub(super) fn allows(self, ip: std::net::IpAddr) -> bool {
        self.plan
            .steps
            .iter()
            .all(|&i| self.rules[i].acl.allows(ip))
    }
    pub(super) fn rates(self) -> impl Iterator<Item = &'a Policy> + Clone {
        self.plan
            .steps
            .iter()
            .map(move |&i| &self.specs[i])
            .filter(|p| p.rate_per_second > 0)
    }
    pub(super) fn limited(self) -> bool {
        self.plan.limited
    }
    pub(super) fn limit(self) -> Option<usize> {
        self.plan.limit
    }
    pub(crate) fn cors(self) -> Option<&'a Policy> {
        self.plan.cors.map(|i| &self.specs[i])
    }
    pub(crate) fn plugin(self) -> Option<(&'a str, &'a crate::model::PluginBinding)> {
        let spec = &self.specs[self.plan.plugin?];
        Some((&spec.id, spec.plugin.as_ref()?))
    }
    pub(super) fn authentication(self) -> Option<(usize, &'a Policy, &'a Credentials)> {
        self.plan
            .key
            .map(|i| (i, &self.specs[i], &self.rules[i].credentials))
    }
    pub(super) fn request(self, h: &mut HeaderMap) -> Result<(), StatusCode> {
        for &i in &self.plan.steps {
            self.rules[i].request.apply(h)?;
        }
        Ok(())
    }
    pub(super) fn response(self, h: &mut HeaderMap) -> Result<(), StatusCode> {
        for &i in &self.plan.steps {
            self.rules[i].response.apply(h)?;
        }
        Ok(())
    }
}
