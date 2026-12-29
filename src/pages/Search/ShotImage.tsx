import { useEffect, useState } from "react";
import { convertFileSrc } from "@tauri-apps/api/core";
import { useTranslation } from "react-i18next";
import { ImageOff } from "lucide-react";
import styles from "./ShotImage.module.css";

/** The picture of a screenshot in a rounded frame, or a note when the file was cleaned up. */
export function ShotImage({
  path,
  small,
  whole,
  className,
}: {
  path: string;
  /** Leaves out the words of the note. */
  small?: boolean;
  /** Shows the whole picture, instead of filling the frame with it. */
  whole?: boolean;
  className?: string;
}) {
  const { t } = useTranslation();
  const [failed, setFailed] = useState(false);
  useEffect(() => setFailed(false), [path]);

  return (
    <span className={`${styles.frame} ${whole ? styles.whole : ""} ${className ?? ""}`}>
      {failed ? (
        <span className={styles.gone}>
          <ImageOff size={small ? 14 : 18} strokeWidth={1.6} />
          {small ? null : t("search.imageGone")}
        </span>
      ) : (
        // onError shows the note when the file was cleaned up. It is not an interaction
        // eslint-disable-next-line jsx-a11y/no-noninteractive-element-interactions
        <img
          src={convertFileSrc(path)}
          alt=""
          loading="lazy"
          decoding="async"
          draggable={false}
          onError={() => setFailed(true)}
        />
      )}
    </span>
  );
}
