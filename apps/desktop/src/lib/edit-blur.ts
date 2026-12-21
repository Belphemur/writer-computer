/** Whether a blur ends an inline edit. A blur that comes with the whole document losing focus (the
 *  window switched away, or a native picker such as the date picker taking focus into its own
 *  surface) is not the user leaving the field: the field gets focus back, and ending the edit
 *  there would close the picker under the user. Only a blur inside the focused document ends it. */
export function blurEndsEdit(doc: Pick<Document, "hasFocus">): boolean {
  return doc.hasFocus();
}
