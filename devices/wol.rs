//! Wake on LAN: verschickt das „Magic Packet“ an eine Netzwerkkarte. Das Paket geht als
//! Broadcast ins lokale Netz, deshalb muss es von einem Gerät im selben Netz gesendet werden.
//! Von unterwegs schickt man den Befehl an ein Gerät zuhause (z. B. den Router oder den Pi).

use std::net::{SocketAddr, UdpSocket};

/// Port, auf den Netzwerkkarten üblicherweise hören (9 oder 7 sind gebräuchlich).
const WOL_PORT: u16 = 9;
/// Standardziel, wenn kein eigener Broadcast angegeben ist.
const DEFAULT_BROADCAST: &str = "255.255.255.255";

/// Liest eine MAC-Adresse. Erlaubt sind `AA:BB:CC:DD:EE:FF`, `AA-BB-…`, `AABB.CCDD.EEFF` und
/// `AABBCCDDEEFF`.
pub fn parse_mac(text: &str) -> Option<[u8; 6]> {
    let trimmed = text.trim();
    if !trimmed
        .chars()
        .all(|c| c.is_ascii_hexdigit() || matches!(c, ':' | '-' | '.' | ' '))
    {
        return None;
    }
    let digits: String = trimmed.chars().filter(|c| c.is_ascii_hexdigit()).collect();
    if digits.len() != 12 {
        return None;
    }
    let mut mac = [0u8; 6];
    for (index, byte) in mac.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&digits[index * 2..index * 2 + 2], 16).ok()?;
    }
    Some(mac)
}

/// Das Magic Packet: sechsmal `FF`, danach sechzehnmal die MAC-Adresse.
pub fn magic_packet(mac: [u8; 6]) -> [u8; 102] {
    let mut packet = [0xFFu8; 102];
    for copy in 0..16 {
        let start = 6 + copy * 6;
        packet[start..start + 6].copy_from_slice(&mac);
    }
    packet
}

/// Sendet das Signal. `broadcast` ist eine IP wie `192.168.1.255`; leer = `255.255.255.255`.
pub fn wake(mac: [u8; 6], broadcast: &str) -> Result<(), String> {
    let host = match broadcast.trim() {
        "" => DEFAULT_BROADCAST,
        other => other,
    };
    let target: SocketAddr = format!("{host}:{WOL_PORT}")
        .parse()
        .map_err(|_| format!("Ungültige Broadcast-Adresse: {host}"))?;
    let socket = UdpSocket::bind("0.0.0.0:0").map_err(|err| err.to_string())?;
    socket.set_broadcast(true).map_err(|err| err.to_string())?;
    socket
        .send_to(&magic_packet(mac), target)
        .map_err(|err| err.to_string())?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_common_mac_formats() {
        let expected = Some([0xAA, 0xBB, 0xCC, 0xDD, 0xEE, 0xFF]);
        assert_eq!(parse_mac("aa:bb:cc:dd:ee:ff"), expected);
        assert_eq!(parse_mac("AA-BB-CC-DD-EE-FF"), expected);
        assert_eq!(parse_mac("aabb.ccdd.eeff"), expected);
        assert_eq!(parse_mac("  AABBCCDDEEFF  "), expected);
    }

    #[test]
    fn rejects_invalid_mac() {
        assert!(parse_mac("aa:bb:cc").is_none());
        assert!(parse_mac("zz:bb:cc:dd:ee:ff").is_none());
        assert!(parse_mac("aa:bb:cc:dd:ee:ff:00").is_none());
        assert!(parse_mac("").is_none());
    }

    #[test]
    fn packet_has_sync_and_sixteen_copies() {
        let mac = [1, 2, 3, 4, 5, 6];
        let packet = magic_packet(mac);
        assert_eq!(packet.len(), 102);
        assert_eq!(&packet[..6], &[0xFF; 6]);
        assert_eq!(&packet[6..12], &mac);
        assert_eq!(&packet[96..102], &mac);
    }
}
