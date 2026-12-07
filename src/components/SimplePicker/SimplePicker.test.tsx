import { Globe } from "lucide-react";
import { renderToStaticMarkup } from "react-dom/server";
import { expect, it } from "vitest";
import { SimplePicker } from "./SimplePicker";

const OPTIONS = [
  { value: "a", label: "Alpha" },
  { value: "b", label: "Beta" },
];

/** 去掉标签，只留用户读得到的文字。 */
const textOf = (html: string) => html.replace(/<[^>]*>/g, "");

// 图标按钮上没有字，读屏靠名字知道它是什么、现在选的是哪个
it("puts only the icon on an icon button, and names it with the title and the value", () => {
  const html = renderToStaticMarkup(
    <SimplePicker
      variant="icon"
      icon={Globe}
      title="Letter"
      className="look"
      value="b"
      options={OPTIONS}
      onChange={() => {}}
    />,
  );
  expect(textOf(html)).toBe("");
  expect(html).toContain('title="Letter"');
  expect(html).toContain('aria-label="Letter: Beta"');
  expect(html).toContain("look");
  // 主题给 select 画边框和底色，图标按钮不要
  expect(html).not.toContain('data-part="select"');
});

// 侧栏底部这种地方不要下拉框的边框：按钮上是图标、当前选项和箭头，样子由调用方给
it("shows the icon, the current option and an arrow on a plain button", () => {
  const html = renderToStaticMarkup(
    <SimplePicker
      variant="plain"
      icon={Globe}
      title="Letter"
      className="look"
      value="b"
      options={OPTIONS}
      onChange={() => {}}
    />,
  );
  expect(textOf(html)).toBe("Beta");
  expect(html.match(/<svg/g)).toHaveLength(2);
  expect(html).toContain("look");
  expect(html).not.toContain('data-part="select"');
});

it("keeps the label and the theme part on the default button", () => {
  const html = renderToStaticMarkup(
    <SimplePicker value="b" options={OPTIONS} onChange={() => {}} />,
  );
  expect(textOf(html)).toContain("Beta");
  expect(html).toContain('data-part="select"');
});
