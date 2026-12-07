import { useTranslation } from "react-i18next";
import { ListFilter } from "lucide-react";
import type { AiProfilesState } from "../../state/aiProfiles";
import type { ControlSize } from "../Button/Button";
import { SimplePicker } from "../SimplePicker/SimplePicker";

interface Props {
  state: AiProfilesState;
  disabled?: boolean;
  size?: ControlSize;
}

/** 下拉框里「默认分类」的值；配置 id 都以 p_ 开头，不会撞 */
const MAIN = "";

/**
 * The picker of the data the AI sees, on the report toolbar: the default categories and each
 * profile. The pick holds on this page only; the profiles are edited in Settings → AI → Summaries.
 */
export function AiProfilePicker({ state, disabled, size = "lg" }: Props) {
  const { t } = useTranslation();
  const options = [
    { value: MAIN, label: t("aiProfiles.main") },
    ...state.list.map(([id, p]) => ({ value: id, label: p.name })),
  ];

  return (
    <SimplePicker
      value={state.selected ?? MAIN}
      options={options}
      onChange={(v) => state.select(v === MAIN ? null : v)}
      disabled={disabled}
      icon={ListFilter}
      size={size}
      title={`${t("aiProfiles.pickerTitle")} · ${t("aiProfiles.pickerThisPage")}`}
    />
  );
}
