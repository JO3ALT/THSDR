#[derive(Debug, PartialEq)]
pub struct Options {
    pub port: Option<String>,
    pub demo: bool,
    pub rssi: bool,
    pub initialize: bool,
}

impl Options {
    pub fn parse(args: &[String]) -> Result<Self, String> {
        let mut options = Self {
            port: None,
            demo: false,
            rssi: true,
            initialize: true,
        };
        for arg in args {
            match arg.as_str() {
                "--demo" => options.demo = true,
                "--no-rssi" => options.rssi = false,
                "--no-init" => options.initialize = false,
                value if value.starts_with('-') => {
                    return Err(format!("Unknown option: {}", value))
                }
                _ if options.port.is_none() => options.port = Some(arg.clone()),
                _ => return Err("Specify only one serial port".into()),
            }
        }
        if options.demo && options.port.is_some() {
            return Err("--demo does not accept a serial port".into());
        }
        if !options.demo && options.port.is_none() {
            return Err("Specify a serial port or --demo".into());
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
    fn demo_requires_no_port() {
        assert!(parse(&["--demo"]).unwrap().demo);
        assert!(!parse(&["--demo", "--no-rssi"]).unwrap().rssi);
        assert!(parse(&["COM5", "--demo"]).is_err());
        assert!(parse(&["--demo", "COM5"]).is_err());
    }
    #[test]
    fn hardware_options_and_invalid_arguments() {
        let options = parse(&["COM5", "--no-rssi", "--no-init"]).unwrap();
        assert_eq!(options.port.as_deref(), Some("COM5"));
        assert!(!options.demo && !options.rssi && !options.initialize);
        for args in [
            &[][..],
            &["--no-rssi"][..],
            &["COM5", "COM6"][..],
            &["--unknown"][..],
        ] {
            assert!(parse(args).is_err());
        }
    }
}
