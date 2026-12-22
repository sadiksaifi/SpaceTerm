# Compile Chrome themes before presentation

Built-in Chrome definitions compile before presentation so derived colors follow one set of authored decisions. Floating surfaces stay in GPUI because native popup views would split interaction, accessibility, and lifecycle ownership between GPUI and AppKit. Opaque presentation is the accessibility contrast fallback because translucency exposes desktop pixels that GPUI cannot sample.
