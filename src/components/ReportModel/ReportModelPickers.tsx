import { useTranslation } from "react-i18next";
import { useNavigate } from "react-router-dom";
import { Brain, Cloud, HardDrive, Link2, Settings2 } from "lucide-react";
import { ROUTES } from "../../config/nav";
import { hasLevels, thinkingLabelKey } from "../../lib/thinkingModes";
import { useReportModel, type ReportModule } from "../../state/reportModel";
import { InlinePicker } from "../InlinePicker/InlinePicker";
import { ReportCloudConfirm } from "./ReportCloudConfirm";
import { checkedModel, modelOptions, routeName } from "./reportModelOptions";

const KIND_ICON = { follow: Link2, cloud: Cloud, local: HardDrive } as const;

/**
 * The two small pickers on a report page: the model and the thinking mode.
 *
 * This is the only place to choose them. A pick is saved at once, and the automatic reports use it
 * too.
 */
export function ReportModelPickers({
  module,
  disabled,
}: {
  module: ReportModule;
  disabled?: boolean;
}) {
  const { t } = useTranslation();
  const navigate = useNavigate();
  const state = useReportModel(module);
  if (!state) return null;

  const models = modelOptions(state, module, t).map((o) => ({
    value: o.value,
    label: o.label,
    detail: o.detail,
    icon: KIND_ICON[o.kind],
    cloud: o.kind === "cloud",
    title: o.kind === "local" ? o.value : undefined,
  }));
  const thinkingNote = hasLevels(state.modes)
    ? "chat.thinkingMode.hintLevels"
    : "chat.thinkingMode.hint";

  return (
    <>
      <InlinePicker
        value={checkedModel(state, module)}
        options={models}
        onChange={state.chooseModel}
        label={routeName(state.route, t)}
        icon={state.route.cloud ? Cloud : HardDrive}
        cloud={Boolean(state.route.cloud)}
        title={t("aiSummary.model.modelGroup")}
        note={models.length === 0 ? t("chat.model.empty") : undefined}
        disabled={disabled}
        onOpen={state.refreshLocal}
        action={{
          label: t("chat.model.manage"),
          icon: Settings2,
          onClick: () => void navigate(ROUTES.settingsAi),
        }}
      />
      <InlinePicker
        value={state.thinking}
        options={state.modes.map((m) => ({ value: m, label: t(thinkingLabelKey(m, state.modes)) }))}
        onChange={state.chooseThinking}
        label={t(thinkingLabelKey(state.thinking, state.modes))}
        icon={Brain}
        title={t("chat.thinkingMode.label")}
        note={t(thinkingNote)}
        disabled={disabled}
      />
      <ReportCloudConfirm state={state} />
    </>
  );
}
