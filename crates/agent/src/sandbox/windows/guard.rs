//! Where the sandbox may run at all. Every build, including release builds, touches accounts,
//! network filters and sandboxed commands only on a machine
//! that can be thrown away: one GitHub lends for a job, or a virtual machine marked for it. On
//! 2026-12-19 a first version froze the PC it was being developed on, where tests run as the user
//! and may become administrator without a prompt (docs/NATIVE-WINDOWS-SANDBOX.md).

use super::sys::registry_text;

/// Keep off until the owner approves use on real machines.
const ALLOW_REAL_MACHINES: bool = false;

/// Set by `.github/workflows/ci.yml`, and by hand in the test machine; nowhere else.
pub const VARIABLE: &str = "CLAUDE_SWITCH_SANDBOX_TESTS";
pub const VALUE: &str = "this-machine-can-be-thrown-away";
/// What makes a VMware machine a test machine: this file, with this text.
const MARKER: &str = r"C:\claude-switch-sandbox-test-machine.txt";
const MARKED: &str = "Claude Switch may set up and break its sandbox on this virtual machine.";

/// What is known of the machine.
#[derive(Default, Clone)]
struct Machine {
    variable: String,
    actions: String,
    runner: String,
    /// The folder of tools GitHub puts on its own machines.
    tools: bool,
    maker: String,
    marker: String,
}

/// Asked first by everything that sets up, uses or removes the sandbox.
pub fn allowed() -> Result<(), String> {
    if ALLOW_REAL_MACHINES {
        return Ok(());
    }
    let var = |k: &str| std::env::var(k).unwrap_or_default();
    if var(VARIABLE) != VALUE {
        return Err(UNAVAILABLE.into());
    }
    let machine = Machine {
        variable: var(VARIABLE),
        actions: var("GITHUB_ACTIONS"),
        runner: var("RUNNER_ENVIRONMENT"),
        tools: std::path::Path::new(r"C:\hostedtoolcache\windows").is_dir(),
        maker: registry_text(r"HARDWARE\DESCRIPTION\System\BIOS", "SystemManufacturer").unwrap_or_default(),
        marker: std::fs::read_to_string(MARKER).unwrap_or_default(),
    };
    decide(&machine).then_some(()).ok_or_else(|| UNAVAILABLE.into())
}

const UNAVAILABLE: &str = "auto mode on Windows is not offered yet. The sandbox is limited to test machines";

/// The variable never does on its own, and neither does the machine.
fn decide(m: &Machine) -> bool {
    let hosted = m.actions == "true" && m.runner == "github-hosted" && m.tools;
    let virtual_machine = m.maker == "VMware, Inc." && m.marker.trim() == MARKED;
    m.variable == VALUE && (hosted || virtual_machine)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The decision only: nothing here starts, sets up or removes anything.
    #[test]
    fn only_a_machine_that_can_be_thrown_away_is_let_through() {
        assert!(!std::hint::black_box(ALLOW_REAL_MACHINES));
        let hosted = Machine {
            variable: VALUE.into(),
            actions: "true".into(),
            runner: "github-hosted".into(),
            tools: true,
            ..Machine::default()
        };
        let guest = Machine {
            variable: VALUE.into(),
            maker: "VMware, Inc.".into(),
            marker: format!("{MARKED}\r\n"),
            ..Machine::default()
        };
        assert!(decide(&hosted) && decide(&guest));
        assert!(!decide(&Machine::default()));
        // The development PC: its maker, and every variable a script could set.
        let pc = "Micro-Star International Co., Ltd.";
        assert!(!decide(&Machine { tools: false, maker: pc.into(), ..hosted.clone() }));
        assert!(!decide(&Machine { maker: pc.into(), ..guest.clone() }), "the marker on another machine");
        assert!(!decide(&Machine { marker: String::new(), ..guest.clone() }), "a virtual machine nobody marked");
        for m in [&hosted, &guest] {
            assert!(!decide(&Machine { variable: String::new(), ..m.clone() }));
            assert!(!decide(&Machine { variable: "1".into(), ..m.clone() }));
        }
        assert!(!decide(&Machine { actions: String::new(), ..hosted.clone() }));
        assert!(!decide(&Machine { runner: "self-hosted".into(), ..hosted }));
    }
}
