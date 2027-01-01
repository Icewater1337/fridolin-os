package pc

import "image"

// Unchanged: two pictures of the same screen show the same, but for a clock for example. What is
// dark says nothing: so look those that switch themselves off, and Windows that installs updates.
func Unchanged(a, b *image.RGBA) bool {
	if a == nil || b == nil || a.Rect != b.Rect || Dark(b) {
		return false
	}
	all, other := 0, 0
	for i := 0; i+4 <= len(a.Pix); i += 4 * 7 {
		all++
		if [4]byte(a.Pix[i:]) != [4]byte(b.Pix[i:]) {
			other++
		}
	}
	return 4*other < all
}

// Dark: it is black, but for a few words.
func Dark(a *image.RGBA) bool {
	all, black := 0, 0
	for i := 0; i+4 <= len(a.Pix); i += 4 * 7 {
		all++
		if max(a.Pix[i], a.Pix[i+1], a.Pix[i+2]) < 16 {
			black++
		}
	}
	return 4*black >= 3*all
}
