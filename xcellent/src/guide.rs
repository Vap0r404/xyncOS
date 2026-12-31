//! What to do after the installation.

const LINE: &str = "======================================================================";

/// The steps for MokManager, whose blue screen shim opens at the next start.
fn approval(code: &str) -> String {
    format!(
        r#"ONE LAST THING: APPROVE THIS COMPUTER'S KEY

Secure Boot only starts systems that are signed with a key it trusts.
Your computer now has its own key, and you approve it once. After the
restart, a blue screen appears. Press any key within 10 seconds. Move with the
arrow keys, and choose with Enter:

  1. Choose "Enroll MOK", and then "Continue".
  2. Choose "Yes", and type this code:   {code}
     Nothing appears while you type. Press Enter at the end.
  3. Choose "Reboot".

Write the code down now, or take a photo. You need it only once.
"#
    )
}

/// How to approve the key without a code, which is also kept in /root.
pub fn by_hand(volume: &str) -> String {
    format!(
        r#"How to use Secure Boot with xyncOS

This computer has its own key, which signs every kernel it installs. Secure
Boot accepts xyncOS once you have approved that key:

  1. Turn Secure Boot on in the firmware settings. If there is a choice of keys,
     allow Microsoft's third-party certificates ("3rd Party CA").
  2. Start xyncOS. A message says "Verification failed". Press Enter, and then
     any key within 10 seconds.
  3. Choose "Enroll key from disk", {volume}, "EFI", "xyncOS",
     "xyncos-mok.cer", "Continue", "Yes" and then "Reboot".

Windows can ask for its BitLocker recovery key after Secure Boot was turned on
or off, so have that key ready first.
"#
    )
}

/// What the text console shows after logging in.
pub fn motd(command: &str) -> String {
    format!("\nWelcome to xyncOS. To start the desktop, type:  {command}\n\n")
}

/// The screen after the installation. `code` is None without Secure Boot, and `desktop` is
/// the command that starts the desktop.
pub fn finished(
    code: Option<&str>,
    secure_boot_is_on: bool,
    superuser: bool,
    desktop: Option<&str>,
) -> String {
    let mut text = format!("\n{LINE}\nxyncOS is installed.\n\n");
    match code {
        Some(code) => {
            text += &approval(code);
            text += "\nIf you miss the blue screen, /root/secure-boot.txt on the new system and\n\
                     the message that you see then explain another way.\n";
            if !secure_boot_is_on {
                text += "\nSecure Boot is off at the moment. Turn it on in the firmware settings\n\
                         after you have approved the key.\n";
            }
        }
        None if secure_boot_is_on => {
            text += "You chose not to use Secure Boot, but it is on. xyncOS does not start\n\
                     until you turn it off in the firmware settings.\n";
        }
        None => {
            text += "Secure Boot is not set up. To use it later, read\n\
                     /root/secure-boot.txt on the new system.\n";
        }
    }
    if let Some(command) = desktop {
        text += &format!("\nTo start the desktop, log in and type `{command}`.\n");
    }
    if superuser {
        text += "\nTo run a command as root, put `doas` before it: `doas xps upgrade`.\n";
    }
    // The live system runs from the medium, and cannot restart without it.
    text += &format!(
        "\nType `reboot`, and remove the installation medium when the screen goes dark.\n{LINE}\n"
    );
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn explains_what_applies() {
        let text = finished(Some("12345678"), true, true, Some("xync-session niri"));
        assert!(text.contains("type this code:   12345678") && !text.contains("is off"));
        assert!(finished(Some("12345678"), false, true, None).contains("Secure Boot is off"));
        assert!(finished(None, true, true, None).contains("until you turn it off"));
        assert!(!finished(None, false, false, None).contains("Enroll MOK"));
        let position = |part| text.find(part).unwrap();
        assert!(position("Type `reboot`") < position("remove the installation medium"));
        assert!(text.contains("doas") && !finished(None, true, false, None).contains("doas"));
        assert!(text.contains("`xync-session niri`"));
        assert!(!finished(None, true, true, None).contains("xync-session"));
        // It has to fit on a text console.
        for text in
            [text, by_hand("XYNC-ESP"), finished(None, true, true, None), motd("xync-session X")]
        {
            assert!(text.lines().all(|line| line.chars().count() <= 80));
        }
    }
}
