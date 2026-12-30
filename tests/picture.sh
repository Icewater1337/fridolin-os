#!/bin/bash
# What a terminal can do, on one page: for a look at the screen.
e=$'\e'
echo "$e[2J$e[H$e[1mfridolin-os$e[0m  $e[4munder$e[0m $e[7mturned$e[0m $e[2mdim$e[0m $e[1;31mbold red$e[0m $e[38;2;255;128;0mtrue color$e[0m $e[48;5;24m on blue $e[0m"
for i in {0..15}; do printf "$e[48;5;${i}m  "; done; echo "$e[0m"
for i in {16..231}; do printf "$e[48;5;${i}m "; (((i - 15) % 72 == 0)) && echo "$e[0m"; done
for i in {232..255}; do printf "$e[48;5;${i}m  "; done; echo "$e[0m"
echo 'The quick brown fox jumps over the lazy dog 0123456789 !"#$%&'"'"'()*+,-./:;<=>?@[\]^_`{|}~'
echo 'THE QUICK BROWN FOX JUMPS OVER THE LAZY DOG äöüÄÖÜß éèêëàâçñÉÈÀÇÑ åÅøØæÆ čšžř «» ‹› €£¥§°²³½'
echo '┌─┬─┐ ╭─┬─╮ ╔═╦═╗ ┏━┳━┓ ╒═╤═╕ ╓─╥─╖ ├┼┤ ░▒▓█ ▁▂▃▄▅▆▇█ ▏▎▍▌▋▊▉█ ▖▗▘▙▚▛▜▝▞▟ ⠋⠙⠹⠸⠼⠴⠦⠧⠇⠏ ⣿'
echo '│ │ │ │ │ │ ║ ║ ║ ┃ ┃ ┃ │ │ │ ║ ║ ║ ╳╱╲ ▲▼◀▶ ◆◇ ■□▪ ●○• ★ ☐☑☒ ⚠ ✓✗ →←↑↓↔ ❯❮ ✻✢✳✶✽ ⎿ … – — ≤≥≠≈∞×÷±'
echo '├─┼─┤ ├─┼─┤ ╠═╬═╣ ┣━╋━┫ ╞═╪═╡ ╟─╫─╢ 漢字 wide 😀 is two places|'
echo '└─┴─┘ ╰─┴─╯ ╚═╩═╝ ┗━┻━┛ ╘═╧═╛ ╙─╨─╜  '"$e(0lqqwqqk$e(B from letters"
echo "$e[5Ccolumn 6$e[2D$e[1P <- 'column', a gap; next: $e[31mred$e[Kto the end"; echo -n "$e[0m"
for i in {1..60}; do echo "line $i"; done >/dev/null
