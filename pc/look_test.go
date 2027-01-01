package pc

import (
	"image"
	"image/color"
	"testing"
)

func TestUnchanged(t *testing.T) {
	pic := func(c uint8, part image.Rectangle) *image.RGBA {
		p := image.NewRGBA(image.Rect(0, 0, 1280, 800))
		for y := range 800 {
			for x := range 1280 {
				if v := (color.RGBA{c, c, c, 255}); image.Pt(x, y).In(part) {
					p.SetRGBA(x, y, color.RGBA{255, 255, 255, 255})
				} else {
					p.SetRGBA(x, y, v)
				}
			}
		}
		return p
	}
	clock, later := pic(90, image.Rect(500, 100, 700, 200)), pic(90, image.Rect(520, 100, 720, 200))
	black := pic(0, image.Rect(600, 400, 680, 420))
	for what, w := range map[string]struct {
		a, b *image.RGBA
		same bool
	}{
		"a minute later":       {clock, later, true},
		"it shuts down":        {clock, black, false},
		"it was dark before":   {black, black, false},
		"there was no picture": {nil, later, false},
		"another size":         {image.NewRGBA(image.Rect(0, 0, 800, 600)), later, false},
	} {
		if Unchanged(w.a, w.b) != w.same {
			t.Errorf("%s: not %v", what, w.same)
		}
	}
}
