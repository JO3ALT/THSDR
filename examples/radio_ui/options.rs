#[derive(Debug, PartialEq)]
pub struct Options {
    /// 指定がなければTH-D75のポートを自動で探す
    pub port: Option<String>,
    pub rssi: bool,
    pub initialize: bool,
}

impl Options {
    pub fn parse(args: &[String]) -> Result<Self, String> {
        let mut options = Self {
            port: None,
            rssi: true,
            initialize: true,
        };
        for arg in args {
            match arg.as_str() {
                "--no-rssi" => options.rssi = false,
                "--no-init" => options.initialize = false,
                value if value.starts_with('-') => {
                    return Err(format!("Unknown option: {}", value))
                }
                _ if options.port.is_none() => options.port = Some(arg.clone()),
                _ => return Err("Specify only one serial port".into()),
            }
        }
        Ok(options)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn parse(args: &[&str]) -> Result<Options, String> {
        Options::parse(&args.iter().map(|s| s.to_string()).collect::<Vec<_>>())
    }
    #[test]
    fn port_is_optional() {
        let options = parse(&[]).unwrap();
        assert!(options.port.is_none() && options.rssi && options.initialize);
    }
    #[test]
    fn hardware_options_and_invalid_arguments() {
        let options = parse(&["COM5", "--no-rssi", "--no-init"]).unwrap();
        assert_eq!(options.port.as_deref(), Some("COM5"));
        assert!(!options.rssi && !options.initialize);
        for args in [&["COM5", "COM6"][..], &["--unknown"][..], &["--demo"][..]] {
            assert!(parse(args).is_err());
        }
    }
}
