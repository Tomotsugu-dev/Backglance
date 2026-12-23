import {
  useImperativeHandle,
  useLayoutEffect,
  useRef,
  type InputHTMLAttributes,
  type ReactNode,
  type Ref,
} from "react";
import styles from "./Checkbox.module.css";

export interface CheckboxProps extends Omit<InputHTMLAttributes<HTMLInputElement>, "type"> {
  /** The text next to the box. Without it, give the box an aria-label */
  children?: ReactNode;
  /** Shows a dash: only some of what the box stands for is on. Pass `checked={false}` with it,
   * so that a click turns everything on */
  indeterminate?: boolean;
  ref?: Ref<HTMLInputElement>;
}

/**
 * A checkbox with its text. `className` goes on the label, for layout; the other props go on
 * the input. The label carries `data-part="checkbox"` for themes.
 */
export function Checkbox({
  children,
  className,
  indeterminate = false,
  ref,
  ...rest
}: CheckboxProps) {
  const box = useRef<HTMLInputElement>(null);
  useImperativeHandle(ref, () => box.current!);
  // HTML has no attribute for the dash, and a click clears it, so it is set after every render
  useLayoutEffect(() => {
    if (box.current) box.current.indeterminate = indeterminate;
  });

  return (
    <label
      className={className ? `${styles.checkbox} ${className}` : styles.checkbox}
      data-part="checkbox"
    >
      <input {...rest} ref={box} type="checkbox" className={styles.box} />
      {children !== undefined ? <span>{children}</span> : null}
    </label>
  );
}
