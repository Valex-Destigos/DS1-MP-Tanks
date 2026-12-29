//! Lightweight non-blocking Matchmaster stdin operator command parser and reader.

use protocol::{NodeId, RegionId, SplitAxis};
use std::io::BufRead;
use tokio::sync::mpsc;

/// Parsed operator command accepted by a server node's interactive stdin console.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum AdminCommand {
    Status,
    Split {
        region_id: RegionId,
        axis: SplitAxis,
        coord: Option<f32>,
        target_node: Option<NodeId>,
    },
    Merge {
        survivor_id: RegionId,
        absorbed_id: RegionId,
    },
    Move {
        region_id: RegionId,
        target_node: NodeId,
    },
    Help,
}

/// Parses a single line of operator console input into an [`AdminCommand`].
///
/// Empty or whitespace-only lines return `Ok(None)`.
pub fn parse_admin_command(line: &str) -> Result<Option<AdminCommand>, String> {
    let tokens: Vec<&str> = line.split_whitespace().collect();
    let Some(&cmd) = tokens.first() else {
        return Ok(None);
    };

    match cmd.to_ascii_lowercase().as_str() {
        "status" => {
            if tokens.len() != 1 {
                return Err("Usage: status".to_owned());
            }
            Ok(Some(AdminCommand::Status))
        }
        "help" | "?" => Ok(Some(AdminCommand::Help)),
        "split" => parse_split(&tokens[1..]).map(Some),
        "merge" => parse_merge(&tokens[1..]).map(Some),
        "move" => parse_move(&tokens[1..]).map(Some),
        other => Err(format!(
            "Unknown command '{other}'. Type 'help' for available commands."
        )),
    }
}

fn parse_split(args: &[&str]) -> Result<AdminCommand, String> {
    if args.len() < 2 || args.len() > 4 {
        return Err("Usage: split <region_id> <x|y> [coord|mid] [node_id]".to_owned());
    }
    let region_id = args[0]
        .parse::<RegionId>()
        .map_err(|_| format!("Invalid region_id '{}'", args[0]))?;
    let axis = match args[1].to_ascii_lowercase().as_str() {
        "x" => SplitAxis::X,
        "y" => SplitAxis::Y,
        other => return Err(format!("Invalid axis '{other}', expected 'x' or 'y'")),
    };
    let coord = match args.get(2).copied() {
        None => None,
        Some(raw) if raw.eq_ignore_ascii_case("mid") || raw == "-" => None,
        Some(raw) => Some(
            raw.parse::<f32>()
                .map_err(|_| format!("Invalid split coordinate '{raw}'"))?,
        ),
    };
    let target_node = match args.get(3).copied() {
        None => None,
        Some(raw) => Some(
            raw.parse::<NodeId>()
                .map_err(|_| format!("Invalid target node_id '{raw}'"))?,
        ),
    };
    Ok(AdminCommand::Split {
        region_id,
        axis,
        coord,
        target_node,
    })
}

fn parse_merge(args: &[&str]) -> Result<AdminCommand, String> {
    if args.len() != 2 {
        return Err("Usage: merge <region_id_1> <region_id_2>".to_owned());
    }
    let survivor_id = args[0]
        .parse::<RegionId>()
        .map_err(|_| format!("Invalid region_id_1 '{}'", args[0]))?;
    let absorbed_id = args[1]
        .parse::<RegionId>()
        .map_err(|_| format!("Invalid region_id_2 '{}'", args[1]))?;
    Ok(AdminCommand::Merge {
        survivor_id,
        absorbed_id,
    })
}

fn parse_move(args: &[&str]) -> Result<AdminCommand, String> {
    if args.len() != 2 {
        return Err("Usage: move <region_id> <node_id>".to_owned());
    }
    let region_id = args[0]
        .parse::<RegionId>()
        .map_err(|_| format!("Invalid region_id '{}'", args[0]))?;
    let target_node = args[1]
        .parse::<NodeId>()
        .map_err(|_| format!("Invalid node_id '{}'", args[1]))?;
    Ok(AdminCommand::Move {
        region_id,
        target_node,
    })
}

/// Returns concise usage text for the operator console.
#[must_use]
pub const fn help_text() -> &'static str {
    "Matchmaster admin commands:\n\
     - status                                        Show active regions, tank counts, and standby nodes\n\
     - split <region_id> <x|y> [coord|mid] [node_id] Split a region along X or Y onto a standby/least-loaded/target node\n\
     - merge <region_id_1> <region_id_2>             Merge two edge-adjacent regions into region_id_1\n\
     - move <region_id> <node_id>                    Migrate a region wholesale to another alive node\n\
     - help                                          Show this command summary"
}

/// Spawns a dedicated background OS thread reading lines from stdin so interactive commands
/// never block the Tokio shard tick loop (works cleanly on Windows and Unix).
#[must_use]
pub fn spawn_stdin_reader() -> mpsc::UnboundedReceiver<String> {
    let (tx, rx) = mpsc::unbounded_channel();
    std::thread::spawn(move || {
        let stdin = std::io::stdin();
        for line in stdin.lock().lines() {
            match line {
                Ok(text) => {
                    if tx.send(text).is_err() {
                        break;
                    }
                }
                Err(_) => break,
            }
        }
    });
    rx
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_all_valid_operator_commands() {
        assert_eq!(parse_admin_command("   ").unwrap(), None);
        assert_eq!(
            parse_admin_command("status").unwrap(),
            Some(AdminCommand::Status)
        );
        assert_eq!(
            parse_admin_command("help").unwrap(),
            Some(AdminCommand::Help)
        );
        assert_eq!(
            parse_admin_command("split 1 y").unwrap(),
            Some(AdminCommand::Split {
                region_id: 1,
                axis: SplitAxis::Y,
                coord: None,
                target_node: None,
            })
        );
        assert_eq!(
            parse_admin_command("split 2 x 1500 4").unwrap(),
            Some(AdminCommand::Split {
                region_id: 2,
                axis: SplitAxis::X,
                coord: Some(1500.0),
                target_node: Some(4),
            })
        );
        assert_eq!(
            parse_admin_command("split 1 y mid 3").unwrap(),
            Some(AdminCommand::Split {
                region_id: 1,
                axis: SplitAxis::Y,
                coord: None,
                target_node: Some(3),
            })
        );
        assert_eq!(
            parse_admin_command("merge 1 3").unwrap(),
            Some(AdminCommand::Merge {
                survivor_id: 1,
                absorbed_id: 3,
            })
        );
        assert_eq!(
            parse_admin_command("move 2 5").unwrap(),
            Some(AdminCommand::Move {
                region_id: 2,
                target_node: 5,
            })
        );
    }

    #[test]
    fn rejects_malformed_operator_commands_with_clear_errors() {
        assert!(parse_admin_command("split 1 z").is_err());
        assert!(parse_admin_command("split 1").is_err());
        assert!(parse_admin_command("split abc x").is_err());
        assert!(parse_admin_command("split 1 x nope").is_err());
        assert!(parse_admin_command("merge 1").is_err());
        assert!(parse_admin_command("move 1 bad").is_err());
        assert!(parse_admin_command("status extra").is_err());
        assert!(parse_admin_command("bogus").is_err());
    }
}
