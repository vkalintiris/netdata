// SPDX-License-Identifier: GPL-3.0-or-later
//! The message of an event, and the texts to search, from its XML:
//!
//! ```xml
//! <Event>
//!   <System>...</System>
//!   <EventData><Data Name='user'>x</Data></EventData>   or UserData, or none
//!   <RenderingInfo Culture='en-US'><Message>...</Message>...</RenderingInfo>
//! </Event>
//! ```

use std::ops::Range;

use quick_xml::{
    Reader,
    escape::resolve_predefined_entity,
    events::{BytesRef, Event},
};

const MESSAGE: &[&str] = &["Event", "RenderingInfo", "Message"];
const EVENT_DATA: &[&str] = &["Event", "EventData"];
const USER_DATA: &[&str] = &["Event", "UserData"];

/// Between the values of an event, so that no text is found across two of them.
const SEPARATOR: &str = " ||| ";

/// The message as users see it: the text of the publisher, and the data of the event.
pub fn message(text: Option<String>, xml: &str, event_id: &str, provider: &str) -> String {
    let mut out = text.unwrap_or_else(|| {
        let provider = match provider {
            "" => "an unknown provider",
            provider => provider,
        };
        format!("Event {event_id} of {provider}.")
    });
    let mut has_data = false;
    for (title, path) in [
        ("Related event data:", EVENT_DATA),
        ("Related user data:", USER_DATA),
    ] {
        if let Some(data) = inner(xml, path).filter(|data| !data.trim().is_empty()) {
            has_data = true;
            out.push_str("\n\n");
            out.push_str(title);
            out.push('\n');
            indent(data, &mut out);
        }
    }
    if !has_data && !xml.is_empty() {
        out.push_str(" Without any related data.");
    }
    out
}

/// The message that the XML has itself: of events that came from another machine, or when the publisher was given.
pub fn rendered_message(xml: &str) -> Option<String> {
    let text = text(inner(xml, MESSAGE)?);
    let text = text.trim_end();
    (!text.is_empty()).then(|| text.to_owned())
}

/// The values of the data of an event, without their names.
pub fn data_values(xml: &str) -> String {
    let mut out = String::new();
    for path in [EVENT_DATA, USER_DATA] {
        let mut reader = Reader::from_str(inner(xml, path).unwrap_or_default());
        let mut value = String::new();
        loop {
            let event = reader.read_event().unwrap_or(Event::Eof);
            if add_text(&event, &mut value) {
                continue;
            }
            let value = std::mem::take(&mut value);
            if !value.trim().is_empty() {
                if !out.is_empty() {
                    out.push_str(SEPARATOR);
                }
                out.push_str(value.trim());
            }
            if matches!(event, Event::Eof) {
                break;
            }
        }
    }
    out
}

/// What is between the tags of an element, which is found by the names on the way to it.
fn inner<'a>(xml: &'a str, path: &[&str]) -> Option<&'a str> {
    let Some((name, rest)) = path.split_first() else {
        return Some(xml);
    };
    let mut reader = Reader::from_str(xml);
    loop {
        match reader.read_event().ok()? {
            Event::Start(tag) => {
                let Range { start, end } = reader.read_to_end(tag.name()).ok()?;
                if tag.local_name().as_ref() == *name {
                    return inner(xml.get(start as usize..end as usize)?, rest);
                }
            }
            Event::Eof => return None,
            _ => {}
        }
    }
}

/// The text of an element, without tags that it may have.
fn text(xml: &str) -> String {
    let mut out = String::with_capacity(xml.len());
    let mut reader = Reader::from_str(xml);
    loop {
        match reader.read_event() {
            Ok(Event::Eof) | Err(_) => break,
            Ok(event) => {
                add_text(&event, &mut out);
            }
        }
    }
    out
}

/// False when it is no text.
fn add_text(event: &Event<'_>, out: &mut String) -> bool {
    let mut add = |text: &str| out.extend(text.chars().filter(|one| *one != '\r'));
    match event {
        Event::Text(text) => add(text),
        Event::CData(text) => add(text),
        Event::GeneralRef(reference) => match resolve(reference) {
            Some(text) => add(&text),
            None => {
                add("&");
                add(reference);
                add(";");
            }
        },
        _ => return false,
    }
    true
}

/// The text of `&lt;`, `&#10;` and the like.
fn resolve(reference: &BytesRef<'_>) -> Option<String> {
    if let Ok(Some(one)) = reference.resolve_char_ref() {
        return Some(one.to_string());
    }
    resolve_predefined_entity(reference).map(str::to_owned)
}

/// Writes XML with each element on a line of its own, one step to the right.
fn indent(xml: &str, out: &mut String) {
    let line = |out: &mut String, level: usize| {
        if !out.ends_with('\n') {
            out.push('\n');
        }
        out.extend(std::iter::repeat_n("  ", level));
    };
    let mut reader = Reader::from_str(xml);
    let (mut level, mut start) = (1, 0);
    let mut has_children = false;
    let mut is_after_tag = true;
    loop {
        let event = reader.read_event();
        let end = reader.buffer_position() as usize;
        let raw = xml.get(start..end).unwrap_or_default();
        match event {
            Ok(Event::Eof) => break,
            // what is no XML is shown as it is
            Err(_) => {
                out.push_str(xml.get(start..).unwrap_or_default());
                break;
            }
            Ok(Event::Start(_)) => {
                line(out, level);
                level += 1;
                has_children = false;
            }
            Ok(Event::Empty(_)) => {
                line(out, level);
                has_children = true;
            }
            Ok(Event::End(_)) => {
                level = level.saturating_sub(1).max(1);
                if has_children {
                    line(out, level);
                }
                has_children = true;
            }
            Ok(_) => {}
        }
        start = end;
        // between tags there may be spaces already
        let is_before_tag = xml
            .get(end..)
            .is_none_or(|rest| rest.is_empty() || rest.starts_with('<'));
        if !(raw.trim().is_empty() && is_after_tag && is_before_tag) {
            out.push_str(raw);
        }
        is_after_tag = raw.starts_with('<');
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LOGON: &str = "<Event xmlns='http://schemas.microsoft.com/win/2004/08/events/event'>\
        <System><Provider Name='Test'/><EventID>4625</EventID></System>\
        <EventData><Data Name='User'>J&amp;J</Data><Data Name='Empty'/><Data Name='Why'>a &lt; b</Data></EventData>\
        <RenderingInfo Culture='en-US'><Message>It&apos;s &quot;J&amp;J&quot; &#169;&#13;&#10;\tnext &amp;quot;&#13;&#10;</Message>\
        <Level>Error</Level></RenderingInfo></Event>";

    #[test]
    fn a_message_has_its_characters_and_the_data() {
        assert_eq!(
            message(rendered_message(LOGON), LOGON, "4625", "Test"),
            "It's \"J&J\" \u{a9}\n\tnext &quot;\n\n\
             Related event data:\n  \
             <Data Name='User'>J&amp;J</Data>\n  \
             <Data Name='Empty'/>\n  \
             <Data Name='Why'>a &lt; b</Data>"
        );
    }

    #[test]
    fn an_event_without_a_message_says_what_it_is() {
        let xml = "<Event><System/><UserData><Log xmlns='x'><Channel>System</Channel><Path/></Log></UserData></Event>";
        assert_eq!(
            message(rendered_message(xml), xml, "104", "Eventlog"),
            "Event 104 of Eventlog.\n\nRelated user data:\n  \
             <Log xmlns='x'>\n    <Channel>System</Channel>\n    <Path/>\n  </Log>"
        );
        assert_eq!(
            message(
                rendered_message("<Event><System/><EventData></EventData></Event>"),
                "<Event><System/><EventData></EventData></Event>",
                "1",
                ""
            ),
            "Event 1 of an unknown provider. Without any related data."
        );
        assert_eq!(message(None, "", "1", "X"), "Event 1 of X.");
    }

    #[test]
    fn values_are_searched_without_their_tags() {
        assert_eq!(data_values(LOGON), "J&J ||| a < b");
        let user = "<Event><UserData><A xmlns:b='no'><B>1</B>\n<C>2</C></A></UserData></Event>";
        assert_eq!(data_values(user), "1 ||| 2");
        assert_eq!(data_values("<Event><System/></Event>"), "");
    }

    #[test]
    fn spaces_in_a_value_stay() {
        let xml = "<Event><EventData> <Data>&lt;a&gt; &amp; b</Data> </EventData></Event>";
        assert_eq!(
            message(None, xml, "1", "X"),
            "Event 1 of X.\n\nRelated event data:\n  <Data>&lt;a&gt; &amp; b</Data>"
        );
    }

    #[test]
    fn broken_xml_does_no_harm() {
        for end in 0..LOGON.len() {
            if let Some(xml) = LOGON.get(..end) {
                message(rendered_message(xml), xml, "1", "X");
                data_values(xml);
            }
        }
        let mut out = String::new();
        indent("<a>1</b> & <c", &mut out);
        assert!(out.contains("<c"), "{out}");
        assert_eq!(text("&unknown; &#xFFFFFFFF;"), "&unknown; &#xFFFFFFFF;");
    }
}
