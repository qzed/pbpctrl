use anyhow::Result;
use futures::StreamExt;
use maestro::protocol::types::{DeviceBatteryInfo, RuntimeInfo, settings_rsp};
use maestro::pwrpc::client::ClientHandle;
use maestro::service::{
    MaestroService,
    settings::{self, SettingValue},
};
use serde_json::{Value, json};
use std::io::{self, Write};

fn emit(frame: &Value) -> Result<()> {
    let mut out = io::stdout().lock();
    writeln!(out, "{frame}")?;
    out.flush()?;
    Ok(())
}

fn battery(reading: Option<DeviceBatteryInfo>) -> Value {
    match reading {
        Some(b) if (0..=100).contains(&b.level) => {
            let status = match b.state {
                1 => "discharging",
                2 => "charging",
                _ => "unknown",
            };
            json!([b.level, status])
        }
        _ => Value::Null,
    }
}

async fn settings_changes(mut service: MaestroService) -> Result<()> {
    let mut subscription = service.subscribe_to_settings_changes()?;
    if let Ok(mode) = service.read_setting(settings::id::CurrentAncrState).await {
        emit(&json!({"anc": mode.as_str()}))?;
    }
    while let Some(response) = subscription.stream().next().await {
        let Some(settings_rsp::ValueOneof::Value(value)) = response?.value_oneof else {
            continue;
        };
        if let Some(SettingValue::CurrentAncrState(mode)) = value.value_oneof.map(Into::into) {
            emit(&json!({"anc": mode.as_str()}))?;
        }
    }
    Ok(())
}

pub async fn runtime(handle: ClientHandle, channel: u32) -> Result<()> {
    let mut service = MaestroService::new(handle, channel);
    let mut subscription = service.subscribe_to_runtime_info()?;
    let mut reports = subscription.stream();
    let settings = settings_changes(service);
    tokio::pin!(settings);
    let mut settings_done = false;
    let mut last = json!({});
    loop {
        tokio::select! {
            // Older firmware can decline the optional settings stream.
            _ = &mut settings, if !settings_done => settings_done = true,
            report = reports.next() => {
                let Some(report) = report else { return Ok(()) };
                if let Some(next) = updated_state(&last, report?) {
                    emit(&next)?;
                    last = next;
                }
            }
        }
    }
}

fn updated_state(last: &Value, info: RuntimeInfo) -> Option<Value> {
    let mut state = last.clone();
    if let Some(b) = info.battery_info {
        state["batteries"] = json!([battery(b.left), battery(b.right), battery(b.case)]);
    }
    if let Some(p) = info.placement {
        state["inCase"] = json!([p.left_bud_in_case, p.right_bud_in_case]);
    }
    (state != *last).then_some(state)
}

#[cfg(test)]
mod tests {
    use super::*;
    use maestro::protocol::types::{BatteryInfo, PlacementInfo};

    #[test]
    fn sparse_updates_preserve_fields_and_ignore_clock_ticks() {
        let info = RuntimeInfo {
            battery_info: Some(BatteryInfo {
                left: Some(DeviceBatteryInfo { level: 0, state: 1 }),
                right: Some(DeviceBatteryInfo {
                    level: 65,
                    state: 2,
                }),
                case: Some(DeviceBatteryInfo {
                    level: -1,
                    state: 0,
                }),
            }),
            ..Default::default()
        };
        let initial = updated_state(&json!({}), info.clone()).unwrap();
        assert_eq!(
            initial,
            json!({"batteries": [[0, "discharging"], [65, "charging"], null]})
        );
        let placement = RuntimeInfo {
            placement: Some(PlacementInfo {
                left_bud_in_case: false,
                right_bud_in_case: true,
            }),
            ..Default::default()
        };
        let next = updated_state(&initial, placement).unwrap();
        assert_eq!(next["inCase"], json!([false, true]));
        assert_eq!(next["batteries"], initial["batteries"]);
        assert_eq!(
            updated_state(
                &next,
                RuntimeInfo {
                    timestamp_ms: 100,
                    ..info
                }
            ),
            None
        );
        let unknown = updated_state(
            &next,
            RuntimeInfo {
                battery_info: Some(BatteryInfo::default()),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(unknown["batteries"], json!([null, null, null]));
    }
}
