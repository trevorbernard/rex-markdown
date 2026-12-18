{
  linkFarm,
  inter,
  jetbrains-mono,
  literata,
  noto-fonts-color-emoji,
}:
let
  jb = "${jetbrains-mono}/share/fonts/truetype";
  lit = "${literata}/share/fonts/truetype";
  # Literata's text cut, for the Claude themes' headings.
  literataFaces =
    map
      (style: {
        name = "Literata-${style}.ttf";
        path = "${lit}/Literata-${style}.ttf";
      })
      [
        "Regular"
        "Italic"
        "SemiBold"
        "SemiBoldItalic"
        "Bold"
        "BoldItalic"
      ];
in
linkFarm "rex-markdown-fonts" (
  [
    {
      name = "Inter.ttc";
      path = "${inter}/share/fonts/truetype/Inter.ttc";
    }
    {
      name = "JetBrainsMono-Regular.ttf";
      path = "${jb}/JetBrainsMono-Regular.ttf";
    }
    {
      name = "JetBrainsMono-Bold.ttf";
      path = "${jb}/JetBrainsMono-Bold.ttf";
    }
    {
      name = "JetBrainsMono-Italic.ttf";
      path = "${jb}/JetBrainsMono-Italic.ttf";
    }
    {
      name = "JetBrainsMono-BoldItalic.ttf";
      path = "${jb}/JetBrainsMono-BoldItalic.ttf";
    }
    {
      name = "NotoColorEmoji.ttf";
      path = "${noto-fonts-color-emoji}/share/fonts/noto/NotoColorEmoji.ttf";
    }
  ]
  ++ literataFaces
)
