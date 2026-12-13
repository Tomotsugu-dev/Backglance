import type { ReactNode } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it, vi } from "vitest";
import type { EncryptionStatus } from "../../api/hindsight";
import { SyncEncryption } from "./SyncEncryption";
import { cleanPassphrase, passphraseProblem } from "./syncPassphrase";

vi.mock("react-i18next", () => ({ useTranslation: () => ({ t: (key: string) => key }) }));
vi.mock("../../api/hindsight", () => ({
  api: {
    newSyncPassphrase: vi.fn(),
    enableSyncEncryption: vi.fn(),
    disableSyncEncryption: vi.fn(),
  },
}));
// 测试跑在 node 里，没有 document.body：弹窗就地渲染
vi.mock("react-dom", async (importOriginal) => ({
  ...(await importOriginal<typeof import("react-dom")>()),
  createPortal: (node: ReactNode) => node,
}));
vi.stubGlobal("document", { body: null });

const OFF: EncryptionStatus = {
  enabled: false,
  reupload: null,
  hasUnreadableCiphertext: false,
  keyUnreadable: false,
};

function render(status: EncryptionStatus): string {
  return renderToStaticMarkup(<SyncEncryption status={status} onChanged={() => {}} />);
}

describe("passphraseProblem", () => {
  it("少于 12 个字符算太短，按字符数算，不按字节", () => {
    expect(passphraseProblem("12345678901", "12345678901")).toBe("tooShort");
    // 12 个汉字有 36 个字节，按字符算刚好够
    const twelve = "一二三四五六七八九十百千";
    expect(passphraseProblem(twelve, twelve)).toBeNull();
  });

  it("两次输入不一样时提示", () => {
    expect(passphraseProblem("correct horse battery", "correct horse battary")).toBe("mismatch");
  });
});

describe("cleanPassphrase", () => {
  it("去掉所有空白，a–z 转大写，和后端派生密钥前的处理一致", () => {
    expect(cleanPassphrase(" 7k2m-qx9p \n0abc\t")).toBe("7K2M-QX9P0ABC");
    expect(cleanPassphrase("correct horse")).toBe("CORRECTHORSE");
  });

  it("只转 a–z，别的字母不动", () => {
    expect(cleanPassphrase("äöü-pass")).toBe("äöü-PASS");
  });
});

describe("SyncEncryption", () => {
  it("没开加密：给开启按钮；云端有别的设备的密文时提示开启", () => {
    const html = render({ ...OFF, hasUnreadableCiphertext: true });
    expect(html).toContain("devices.cloud.encryption.actions.enable");
    expect(html).toContain("devices.cloud.encryption.hint.peerEncrypted");
    expect(html).not.toContain("devices.cloud.encryption.actions.disable");
  });

  it("已开启：给更换口令和关闭；解不开的密文提示可能是口令不同", () => {
    const html = render({ ...OFF, enabled: true, hasUnreadableCiphertext: true });
    expect(html).toContain("devices.cloud.encryption.actions.change");
    expect(html).toContain("devices.cloud.encryption.actions.disable");
    expect(html).toContain("devices.cloud.encryption.hint.otherPassphrase");
  });

  it("重传中显示进度条", () => {
    const html = render({ ...OFF, enabled: true, reupload: { done: 370, total: 740 } });
    expect(html).toContain("devices.cloud.encryption.reupload");
    expect(html).toContain("width:50%");
  });

  it("本机密钥打不开：就地输口令恢复，不给更换口令", () => {
    const html = render({ ...OFF, enabled: true, keyUnreadable: true });
    expect(html).toContain("devices.cloud.encryption.state.keyUnreadable");
    expect(html).toContain("devices.cloud.encryption.actions.restore");
    expect(html).not.toContain("devices.cloud.encryption.actions.change");
  });
});
