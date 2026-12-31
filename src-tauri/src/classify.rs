#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceProfile {
    pub role: &'static str,
    pub kind: &'static str,
}

pub fn classify(protocol: &str, model: Option<&str>, name: &str) -> DeviceProfile {
    let model = model.unwrap_or("").to_ascii_lowercase();
    let name = name.to_ascii_lowercase();
    let haystack = format!("{model} {name}");

    if haystack.contains("audioaccessory") || haystack.contains("homepod") {
        return DeviceProfile {
            role: "audio",
            kind: "HomePod",
        };
    }
    if haystack.contains("appletv") || haystack.contains("apple tv") {
        return DeviceProfile {
            role: "display",
            kind: "Apple TV",
        };
    }
    if haystack.contains("nest hub") || haystack.contains("nest hub max") {
        return DeviceProfile {
            role: "display",
            kind: "Nest Hub",
        };
    }
    if haystack.contains("chromecast audio") {
        return DeviceProfile {
            role: "audio",
            kind: "Cast speaker",
        };
    }
    if haystack.contains("android tv")
        || haystack.contains("googletv")
        || haystack.contains("google tv")
        || haystack.contains("chromecast")
        || haystack.contains("shield")
        || haystack.contains("nvidia")
    {
        return DeviceProfile {
            role: "display",
            kind: "Android TV",
        };
    }
    if haystack.contains("nest mini")
        || haystack.contains("nest audio")
        || haystack.contains("google home mini")
        || haystack.contains("google home max")
        || haystack.contains("home mini")
    {
        return DeviceProfile {
            role: "audio",
            kind: "Nest speaker",
        };
    }
    if protocol == "cast" {
        if haystack.contains("tv") || haystack.contains("hub") {
            return DeviceProfile {
                role: "display",
                kind: "Cast display",
            };
        }
        return DeviceProfile {
            role: "audio",
            kind: "Cast speaker",
        };
    }
    DeviceProfile {
        role: "audio",
        kind: "AirPlay speaker",
    }
}

pub fn is_display(protocol: &str, model: Option<&str>, name: &str) -> bool {
    classify(protocol, model, name).role == "display"
}

pub fn is_computer(model: Option<&str>, name: &str, host: &str) -> bool {
    let model = model.unwrap_or("").to_ascii_lowercase();
    let haystack = format!(
        "{} {} {}",
        model,
        name.to_ascii_lowercase(),
        host.to_ascii_lowercase()
    );
    if model.starts_with("mac") || model.starts_with("imac") {
        return true;
    }
    [
        "macbook",
        "imac",
        "mac mini",
        "macmini",
        "mac studio",
        "macstudio",
        "mac pro",
        "macpro",
        "laptop",
    ]
    .iter()
    .any(|needle| haystack.contains(needle))
}

#[cfg(test)]
mod tests {
    use super::classify;

    #[test]
    fn classifies_homepod_and_apple_tv() {
        let speaker = classify("airplay", Some("AudioAccessory6,1"), "ExampleSpeaker");
        assert_eq!(speaker.role, "audio");
        assert_eq!(speaker.kind, "HomePod");
        let tv = classify("airplay", Some("AppleTV11,1"), "ExampleTV");
        assert_eq!(tv.role, "display");
        assert_eq!(tv.kind, "Apple TV");
    }

    #[test]
    fn classifies_nest_speakers_and_hubs() {
        let mini = classify("cast", Some("Google Nest Mini"), "Kitchen");
        assert_eq!(mini.role, "audio");
        assert_eq!(mini.kind, "Nest speaker");
        let hub = classify("cast", Some("Google Nest Hub"), "Living Room");
        assert_eq!(hub.role, "display");
        assert_eq!(hub.kind, "Nest Hub");
        let chromecast_audio = classify("cast", Some("Chromecast Audio"), "Patio");
        assert_eq!(chromecast_audio.role, "audio");
    }

    #[test]
    fn hides_computers_and_keeps_speakers_and_tvs() {
        assert!(super::is_computer(
            Some("MacBookPro18,3"),
            "MacBook Pro",
            "MacBook-Pro.local"
        ));
        assert!(super::is_computer(Some("Mac16,1"), "Studio", "mac.local"));
        assert!(super::is_computer(None, "Travel Laptop", "laptop.local"));
        assert!(!super::is_computer(
            Some("AudioAccessory6,1"),
            "ExampleSpeaker",
            "ExampleSpeaker.local"
        ));
        assert!(!super::is_computer(
            Some("AppleTV11,1"),
            "ExampleTV",
            "ExampleTV.local"
        ));
    }
}
