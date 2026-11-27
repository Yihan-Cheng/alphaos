//! AlphaOS boot banner, replacing the inherited Chronix artwork.

use hal::println;

// Use ASCII so every character survives the early serial console.
const BANNER: &str = r#"
    ###    ##           ##                 #####    #####
   ## ##   ##           ##                ##   ##  ##   ##
  ##   ##  ##  ## ###   ## ###    #####   ##   ##  ##
  #######  ##  ###  ##  ###  ##       ##  ##   ##   #####
  ##   ##  ##  ##   ##  ##   ##   ######  ##   ##       ##
  ##   ##  ##  ###  ##  ##   ##  ##   ##  ##   ##  ##   ##
  ##   ##  ##  ## ###   ##   ##   ######   #####    #####
               ##
               ##

  AlphaOS (Chronix-derived baseline)
"#;

/// Print the banner from the primary hart during boot.
pub fn print_banner() {
    println!("{}", BANNER);
}
