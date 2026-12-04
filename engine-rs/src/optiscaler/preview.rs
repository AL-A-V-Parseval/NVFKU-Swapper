//! Read-only A2 plan. Callers supply discovery and provider outcomes explicitly.
use super::{launch_options, select_proxy};
use crate::{
    anticheat, model,
    plan::{Action, ActionKind, Check, Missing, RoutePlan, Severity},
    providers::Component,
    steam::Game,
};
use std::collections::BTreeSet;

pub fn plan(
    game: &Game,
    component: Result<&Component, &str>,
    candidates: Result<&[model::Candidate], &str>,
    recorded: Option<&str>,
    installed: Option<&str>,
    chinese: bool,
) -> RoutePlan {
    let tr = |en, zh| if chinese { zh } else { en };
    let dir = game
        .launch_exe
        .as_deref()
        .and_then(std::path::Path::parent)
        .unwrap_or(&game.install_dir);
    let mut plan = RoutePlan {
        route: "a2".into(),
        title: tr("OptiScaler direct", "OptiScaler 直连").into(),
        game: game.name.clone(),
        game_dir: game.install_dir.clone(),
        summary: tr(
            "One proxy DLL, with no prerequisite to install.",
            "只需要一个代理 DLL，无需安装前置组件。",
        )
        .into(),
        detail: tr(
            "OptiScaler runs DLSS-NR on the game's DLSS output. Open its overlay with Insert.",
            "OptiScaler 在游戏的 DLSS 输出上运行 DLSS-NR，按 Insert 打开叠层。",
        )
        .into(),
        manual_steps: [
            tr(
                "Launch with the shown options and enable DLSS in the game.",
                "使用所示启动选项启动游戏，并在游戏中启用 DLSS。",
            ),
            tr(
                "Open the OptiScaler overlay (Insert) to check DLSS-NR.",
                "按 Insert 打开 OptiScaler 叠层，确认 DLSS-NR 已生效。",
            ),
        ]
        .into_iter()
        .map(str::to_owned)
        .collect(),
        ..RoutePlan::default()
    };
    let mut check = |name: &str, severity, detail: String, fix: Option<&str>| {
        plan.checks.push(Check {
            name: name.into(),
            severity,
            detail,
            fix: fix.map(str::to_owned),
        });
    };
    let status = |ok| if ok { Severity::Ok } else { Severity::Blocker };
    let bits_ok = game.bitness == Some(64);
    let bits = game.bitness.map_or_else(
        || tr("unknown", "未知").into(),
        |b| format!("{b} {}", tr("bit", "位")),
    );
    check(
        tr("bitness", "位数"),
        status(bits_ok),
        bits,
        (!bits_ok).then_some(tr("OptiScaler is 64-bit only", "OptiScaler 仅支持 64 位")),
    );
    let api_ok = matches!(game.rendering_api, Some("DirectX 11" | "DirectX 12"));
    check(
        tr("rendering API", "渲染 API"),
        status(api_ok),
        game.rendering_api.unwrap_or(tr("unknown", "未知")).into(),
        (!api_ok).then_some(tr(
            "Use a DirectX 11 or DirectX 12 game",
            "请选择 DirectX 11 或 DirectX 12 游戏",
        )),
    );
    let names = game
        .native_dlss
        .iter()
        .filter_map(|p| p.file_name()?.to_str())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect::<Vec<_>>();
    check(
        tr("native DLSS", "自带 DLSS"),
        status(!names.is_empty()),
        if names.is_empty() {
            tr(
                "no DLSS runtime in the game folder",
                "游戏目录中没有 DLSS 运行时",
            )
            .into()
        } else {
            names.join(tr(", ", "、"))
        },
        None,
    );
    if game.launch_exe.is_none() {
        check(
            tr("executable", "可执行文件"),
            Severity::Blocker,
            tr(
                "game executable was not identified",
                "未识别到游戏可执行文件",
            )
            .into(),
            None,
        );
    }
    let proxy = match select_proxy(dir, recorded, installed) {
        Ok((proxy, reuse)) => {
            check(
                tr("proxy slot", "代理 DLL 位置"),
                Severity::Ok,
                if reuse {
                    format!("{}: {proxy}", tr("reuse recorded slot", "复用已记录的位置"))
                } else {
                    format!("{}: {proxy}", tr("free slot", "可用位置"))
                },
                None,
            );
            plan.launch_options = Some(launch_options(proxy));
            Some(proxy)
        }
        Err(error) => {
            check(
                tr("proxy slot", "代理 DLL 位置"),
                Severity::Blocker,
                format!(
                    "{}: {error}",
                    tr("could not select a proxy", "无法选择代理 DLL")
                ),
                None,
            );
            None
        }
    };
    check(
        tr("extractor", "解压工具"),
        Severity::Ok,
        tr("built-in 7z decoder", "内置 7z 解码器").into(),
        None,
    );
    match component {
        Ok(component) => {
            check(
                tr("upstream release", "上游版本"),
                Severity::Ok,
                format!("{} ({})", component.version, component.name),
                None,
            );
            if let Some(proxy) = proxy {
                plan.actions.push(Action {
                    kind: ActionKind::Copy,
                    destination: dir.join(proxy).display().to_string(),
                    source: Some(format!("{} {}", component.name, component.version)),
                    reason: tr("Extract the OptiScaler DLL", "解压 OptiScaler DLL").into(),
                    optional: false,
                });
            }
        }
        Err(error) => check(
            tr("upstream release", "上游版本"),
            Severity::Warning,
            format!("{}: {error}", tr("release unavailable", "无法解析版本")),
            None,
        ),
    }
    match candidates.map(model::best) {
        Ok(Some(model)) => {
            let tested = model.verdict == model::Verdict::Tested;
            check(
                tr("DLSS NR model", "DLSS NR 模型"),
                if tested {
                    Severity::Ok
                } else {
                    Severity::Warning
                },
                format!(
                    "{}: {}",
                    if tested {
                        tr("tested build", "已测试版本")
                    } else {
                        tr("untested build", "未测试版本")
                    },
                    model.path.display()
                ),
                None,
            );
            let target = dir.join(crate::model::NAME);
            plan.actions.push(Action {
                kind: ActionKind::Copy,
                optional: model.inside_game,
                destination: target.display().to_string(),
                source: Some(model.path.display().to_string()),
                reason: tr(
                    "DLSS-NR reads the model beside the executable",
                    "DLSS-NR 从可执行文件旁读取模型",
                )
                .into(),
            });
        }
        outcome => {
            let detail = match outcome {
                Err(error) => format!(
                    "{}: {error}",
                    tr("model discovery incomplete", "模型扫描未完成")
                ),
                _ => tr(
                    "no usable nvngx_dlssnr.dll found",
                    "未找到可用的 nvngx_dlssnr.dll",
                )
                .into(),
            };
            check(
                tr("DLSS NR model", "DLSS NR 模型"),
                Severity::Blocker,
                detail,
                Some(tr(
                    "Run nvfku model --fetch or supply a verified build",
                    "运行 nvfku model --fetch 或提供已校验的版本",
                )),
            );
            plan.missing.push(Missing {
                what: model::NAME.into(),
                why: tr("The DLSS-NR pass requires this model", "DLSS-NR 需要该模型").into(),
                how_to_get: "nvfku model --fetch".into(),
                blocking: true,
            });
        }
    }
    plan.actions.push(Action {
        kind: ActionKind::Write,
        destination: dir.join("OptiScaler.ini").display().to_string(),
        source: None,
        reason: tr("Write the [DlssNr] section", "写入 [DlssNr] 段").into(),
        optional: false,
    });
    let detected = anticheat::detect(game);
    if !detected.permits_install() {
        check(
            tr("anti-cheat", "反作弊"),
            Severity::Blocker,
            if detected.products.is_empty() {
                tr("inspection incomplete", "检查未完成").into()
            } else {
                detected.products.join(tr(", ", "、"))
            },
            None,
        );
    }
    plan
}
