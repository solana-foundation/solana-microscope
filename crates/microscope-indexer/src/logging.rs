use std::io::Write;

use tokio::sync::mpsc::UnboundedSender;

const STRUCTURED_TARGET_PREFIX: &str = "microscope::";
const REDACTED_QUERY: &str = "?<redacted>";

/// With a sink (backfill mode), structured records are diverted to it for a
/// backdated Loki push instead of stdout, where Alloy would re-ingest them
/// with the current time. Everything else logs normally.
pub fn init(record_sink: Option<UnboundedSender<Option<String>>>) {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info"))
        .format(move |buffer, record| {
            if is_structured_target(record.target()) {
                match &record_sink {
                    Some(sink) => {
                        let _ = sink.send(Some(record.args().to_string()));
                        Ok(())
                    }
                    None => writeln!(buffer, "{}", record.args()),
                }
            } else {
                writeln!(
                    buffer,
                    "{} {:<5} [{}] {}",
                    buffer.timestamp(),
                    record.level(),
                    record.target(),
                    redact_url_queries(&record.args().to_string())
                )
            }
        })
        .init();
}

fn is_structured_target(target: &str) -> bool {
    target.starts_with(STRUCTURED_TARGET_PREFIX)
}

fn redact_url_queries(message: &str) -> String {
    let mut redacted = String::with_capacity(message.len());
    let mut rest = message;

    while let Some(scheme_at) = rest.find("://") {
        let authority_at = scheme_at + "://".len();
        let url_end = rest[authority_at..]
            .find(cannot_appear_in_url)
            .map_or(rest.len(), |offset| authority_at + offset);
        match rest[authority_at..url_end].find('?') {
            Some(query_at) => {
                redacted.push_str(&rest[..authority_at + query_at]);
                redacted.push_str(REDACTED_QUERY);
            }
            None => redacted.push_str(&rest[..url_end]),
        }
        rest = &rest[url_end..];
    }
    redacted.push_str(rest);
    redacted
}

fn cannot_appear_in_url(character: char) -> bool {
    character.is_whitespace()
        || matches!(
            character,
            '"' | '<' | '>' | '\\' | '^' | '`' | '{' | '|' | '}'
        )
}

#[cfg(test)]
mod tests;
