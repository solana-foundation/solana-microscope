use crate::datasource::{endpoints, Endpoint};

pub fn endpoint(url: &str) -> Endpoint {
    endpoints(url, None, None, None).unwrap().remove(0)
}
