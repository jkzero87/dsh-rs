//! args — the arguments of the subcommands, parsed by the one parser that
//! plan and run share. A word that starts with "--" is an option: a known
//! one takes the next word as its value, and an unknown one is an Err
//! naming it, with the usage. The positional is the one word that is not an
//! option or its value: two is an Err naming the second. [`parse`] requires
//! it — none is an Err with the usage — and [`parse_optional`] carries it
//! as None when it is missing. Options may come after the positional.

/// The result of the parse.
pub struct Args {
    /// The values of the options, in the order given; an option given
    /// twice carries both values, in order.
    pub values: Vec<(String, Vec<String>)>,
    /// The one positional word: None when the subcommand allows none.
    pub positional: Option<String>,
}

/// Parses `args` against `options` — the known flags, each a word like
/// "--repo" — with `usage`, the message of the Err when the positional is
/// missing or a flag's value is missing. The positional is required.
pub fn parse(args: &[String], options: &[&str], usage: &str) -> Result<Args, String> {
    let parsed = parse_optional(args, options, usage)?;
    match parsed.positional {
        Some(_) => Ok(parsed),
        None => Err(usage.to_string()),
    }
}

/// The same parse with the positional optional: None when it is missing.
pub fn parse_optional(args: &[String], options: &[&str], usage: &str) -> Result<Args, String> {
    let mut values: Vec<(String, Vec<String>)> = Vec::new();
    let mut positional: Option<String> = None;
    let mut i = 0;
    while i < args.len() {
        let word = args[i].as_str();
        if let Some(flag) = options.iter().find(|option| **option == word) {
            // A known option takes the next word as its value.
            i += 1;
            let value = args
                .get(i)
                .cloned()
                .ok_or_else(|| usage.to_string())?;
            match values.iter_mut().find(|(f, _)| f == *flag) {
                Some((_, vs)) => vs.push(value),
                None => values.push(((*flag).to_string(), vec![value])),
            }
            i += 1;
        } else if word.starts_with("--") {
            return Err(format!("unknown option {word}: {usage}"));
        } else {
            // The positional, or a second one.
            if positional.is_some() {
                return Err(format!("the second positional is {word}: {usage}"));
            }
            positional = Some(word.to_string());
            i += 1;
        }
    }
    Ok(Args {
        values,
        positional,
    })
}

/// The values of one option, in the order given; empty when it was not
/// given.
pub fn values_of(args: &Args, flag: &str) -> Vec<String> {
    args.values
        .iter()
        .filter(|(f, _)| f == flag)
        .flat_map(|(_, vs)| vs.iter().cloned())
        .collect()
}

/// The last value of one option, or None when it was not given.
pub fn last_of(args: &Args, flag: &str) -> Option<String> {
    values_of(args, flag).pop()
}