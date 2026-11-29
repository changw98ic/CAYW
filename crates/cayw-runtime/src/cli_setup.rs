use cayw_runtime::{
    HeadlessConfig, ProviderConfig,
    local_cli::{LocalPaths, save_config_unbounded},
};
use serde_json::{Value, json};
use std::{
    error::Error,
    fs::File,
    io::{self, BufRead, IsTerminal, Read, Write},
    path::Path,
};

type Result<T> = std::result::Result<T, Box<dyn Error>>;

pub fn configure_local(paths: &LocalPaths) -> Result<bool> {
    configure_local_with(
        paths,
        &mut io::stdin().lock(),
        &mut io::stderr().lock(),
        io::stdin().is_terminal(),
    )
}

fn configure_local_with(
    paths: &LocalPaths,
    input: &mut impl BufRead,
    output: &mut impl Write,
    terminal: bool,
) -> Result<bool> {
    if let Some(existing) = crate::cli_settings::selected_model(paths)? {
        writeln!(
            output,
            "当前工作区已选择模型：{}。继续填写可替换设备上的 configured 方案，并把它设为这个工作区的选用方案。取消会保留原方案。",
            existing.id()
        )?;
    }
    let Some(model) = read_model(input, output, terminal)? else {
        writeln!(output, "已取消配置，原模型方案未改动。")?;
        return Ok(false);
    };
    let path = paths.data_dir.join("models.json");
    writeln!(output, "将保存设备模型方案：{}", path.display())?;
    if !confirm(input, output, "保存配置吗？[Y/n] ")? {
        writeln!(output, "已取消配置，原模型方案未改动。")?;
        return Ok(false);
    }
    crate::cli_settings::save_configured_model(paths, model)?;
    writeln!(output, "模型方案已保存：{}", path.display())?;
    writeln!(
        output,
        "如填写了密钥，密钥会以明文保存在这个仅限当前用户读取的普通配置文件中。"
    )?;
    writeln!(output, "已有 Client 会尝试即时应用这个工作区的新模型。")?;
    Ok(true)
}

pub fn configure(path: &Path) -> Result<bool> {
    configure_with(
        path,
        &mut io::stdin().lock(),
        &mut io::stderr().lock(),
        io::stdin().is_terminal(),
    )
}

fn configure_with(
    path: &Path,
    input: &mut impl BufRead,
    output: &mut impl Write,
    terminal: bool,
) -> Result<bool> {
    let original = match File::open(path) {
        Ok(mut file) => {
            if !file.metadata()?.is_file() {
                return Err("显式配置必须是普通文件，未修改文件".into());
            }
            let mut bytes = Vec::new();
            file.read_to_end(&mut bytes)?;
            Some(bytes)
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => None,
        Err(error) => return Err(error.into()),
    };
    let mut configuration: Value = original
        .as_deref()
        .map(serde_json::from_slice)
        .transpose()?
        .unwrap_or_else(|| json!({"permissions": []}));
    let existing: HeadlessConfig = serde_json::from_value(configuration.clone())?;
    if let Some(model) = existing.model() {
        model.validate()?;
        writeln!(
            output,
            "配置文件原有模型：{}。继续填写可替换，取消会保留原配置。",
            model.id()
        )?;
    }
    let Some(model) = read_model(input, output, terminal)? else {
        writeln!(output, "已取消配置，原配置未改动。")?;
        return Ok(false);
    };
    configuration
        .as_object_mut()
        .ok_or("配置文件必须是 JSON 对象，未修改文件")?
        .insert("model".into(), serde_json::to_value(&model)?);
    let checked: HeadlessConfig = serde_json::from_value(configuration.clone())?;
    checked.into_runtime_config()?;
    writeln!(output, "将保存模型配置：{}", path.display())?;
    if !confirm(input, output, "保存配置吗？[Y/n] ")? {
        writeln!(output, "已取消配置，原配置未改动。")?;
        return Ok(false);
    }
    let mut bytes = serde_json::to_vec_pretty(&configuration)?;
    bytes.push(b'\n');
    if original.is_some() {
        cayw_runtime::local_cli::tighten_explicit_config(path)?;
    }
    save_config_unbounded(path, original.as_deref(), &bytes)?;
    writeln!(output, "模型配置已保存：{}", path.display())?;
    writeln!(
        output,
        "如填写了密钥，密钥会以明文保存在这个仅限当前用户读取的普通配置文件中。"
    )?;
    writeln!(
        output,
        "下一次显式 Headless 启动时运行 `cayw serve --config {}`，并同时提供 --db 和 --token-env。",
        shell_path(path)
    )?;
    Ok(true)
}

fn read_model(
    input: &mut impl BufRead,
    output: &mut impl Write,
    terminal: bool,
) -> Result<Option<ProviderConfig>> {
    writeln!(
        output,
        "选择模型服务：1) OpenAI  2) Anthropic  3) Gemini  4) Magpie"
    )?;
    writeln!(
        output,
        "这里只填写配置，不会发送模型请求。密钥可留空；填写后会明文保存在普通本地文件。"
    )?;
    let service = loop {
        let Some(value) = answer(input, output, "模型服务 [1-4 或名称]：", None)? else {
            return Ok(None);
        };
        match value.to_ascii_lowercase().as_str() {
            "1" | "openai" => break "openai",
            "2" | "anthropic" => break "anthropic",
            "3" | "gemini" => break "gemini",
            "4" | "magpie" => break "magpie",
            _ => writeln!(output, "请选择 1-4，或输入对应的服务名称。")?,
        }
    };
    let (default_api, default_base, apis) = match service {
        "openai" => (
            "chat_completions",
            "https://api.openai.com/v1",
            &["chat_completions", "responses"][..],
        ),
        "anthropic" => (
            "messages",
            "https://api.anthropic.com/v1",
            &["messages"][..],
        ),
        "gemini" => (
            "stream_generate_content",
            "https://generativelanguage.googleapis.com/v1beta",
            &["stream_generate_content", "generate_content"][..],
        ),
        _ => (
            "chat_completions",
            "http://127.0.0.1:3425/v1",
            &[
                "chat_completions",
                "responses",
                "messages",
                "stream_generate_content",
                "generate_content",
            ][..],
        ),
    };
    writeln!(output, "可选接口格式：{}", apis.join(" / "))?;
    let api = loop {
        let Some(value) = answer(
            input,
            output,
            &format!("接口格式 [{default_api}]："),
            Some(default_api),
        )?
        else {
            return Ok(None);
        };
        if apis.contains(&value.as_str()) {
            break value;
        }
        writeln!(output, "该服务不支持这个接口格式，请从上面的列表选择。")?;
    };
    let version = match api.as_str() {
        "messages" => "2023-06-01",
        "stream_generate_content" | "generate_content" => "v1beta",
        _ => "v1",
    };
    let base = if service == "magpie" && version == "v1beta" {
        "http://127.0.0.1:3425/v1beta"
    } else {
        default_base
    };
    let Some(base_url) = answer(input, output, &format!("服务地址 [{base}]："), Some(base))?
    else {
        return Ok(None);
    };
    let Some(id) = answer(input, output, "模型名称（按服务提供的名称填写）：", None)?
    else {
        return Ok(None);
    };
    let Some(api_key) = secret_answer(input, output, terminal)? else {
        return Ok(None);
    };
    let api_key = (!api_key.is_empty()).then_some(api_key);
    let (limit_prompt, limit_default) = if api == "messages" {
        ("单次输出 token 上限（Messages 接口必填）：", None)
    } else {
        ("单次输出 token 上限（留空则 CAYW 不设上限）：", Some(""))
    };
    let max_output_tokens = loop {
        let Some(value) = answer(input, output, limit_prompt, limit_default)? else {
            return Ok(None);
        };
        if value.is_empty() {
            break None;
        }
        if let Ok(limit) = value.parse::<u64>()
            && limit > 0
        {
            break Some(limit);
        }
        writeln!(output, "请输入大于 0 的整数。")?;
    };
    let default_window = cayw_context::DEFAULT_CONTEXT_WINDOW.to_string();
    let max_window = cayw_context::MAX_CONTEXT_WINDOW;
    let context_window = loop {
        let Some(value) = answer(
            input,
            output,
            &format!("上下文窗口 token 数 [{default_window}]："),
            Some(&default_window),
        )?
        else {
            return Ok(None);
        };
        if let Ok(limit) = value.parse::<u64>()
            && (1..=max_window).contains(&limit)
        {
            break limit;
        }
        writeln!(output, "请输入 1 到 {max_window} 的整数。")?;
    };
    let Some(tokenizer) = answer(input, output, "tokenizer 标识（可留空）：", Some(""))?
    else {
        return Ok(None);
    };
    let mut model = json!({
        "service":service, "api":api, "base_url":base_url, "id":id,
        "api_version":version, "api_key":api_key, "context_window":context_window
    });
    if let Some(limit) = max_output_tokens {
        model["max_output_tokens"] = json!(limit);
    }
    if !tokenizer.is_empty() {
        model["tokenizer"] = json!(tokenizer);
    }
    let model: ProviderConfig = serde_json::from_value(model)?;
    model.validate()?;
    Ok(Some(model))
}

fn secret_answer(
    input: &mut impl BufRead,
    output: &mut impl Write,
    terminal: bool,
) -> io::Result<Option<String>> {
    let prompt = "模型密钥（输入隐藏；可留空，表示该服务不需要认证）：";
    if !terminal {
        // Keep redirected input and synthetic CLI fixtures independent of /dev/tty.
        return answer(input, output, prompt, Some(""));
    }
    write!(output, "{prompt}")?;
    output.flush()?;
    // Never fall back to an echoed terminal read if hiding input fails.
    let value = match rpassword::read_password() {
        Ok(value) => value,
        Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(error) => return Err(error),
    };
    Ok(Some(value.trim().to_owned()))
}

fn answer(
    input: &mut impl BufRead,
    output: &mut impl Write,
    prompt: &str,
    default: Option<&str>,
) -> io::Result<Option<String>> {
    loop {
        write!(output, "{prompt}")?;
        output.flush()?;
        let mut value = String::new();
        if input.read_line(&mut value)? == 0 {
            return Ok(None);
        }
        let value = value.trim();
        if !value.is_empty() {
            return Ok(Some(value.to_owned()));
        }
        if let Some(default) = default {
            return Ok(Some(default.to_owned()));
        }
        writeln!(output, "此项必填。")?;
    }
}

fn confirm(input: &mut impl BufRead, output: &mut impl Write, prompt: &str) -> io::Result<bool> {
    loop {
        let Some(value) = answer(input, output, prompt, Some("y"))? else {
            return Ok(false);
        };
        match value.to_ascii_lowercase().as_str() {
            "y" | "yes" | "是" => return Ok(true),
            "n" | "no" | "否" => return Ok(false),
            _ => writeln!(output, "请输入 y 或 n。")?,
        }
    }
}

fn shell_path(path: &Path) -> String {
    format!("'{}'", path.to_string_lossy().replace('\'', "'\"'\"'"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blank_output_limit_stays_unset() {
        let mut input = "4\n\n\nopencode-go/glm-5.3\n\n\n\n\n".as_bytes();
        let model = read_model(&mut input, &mut Vec::new(), false)
            .unwrap()
            .unwrap();
        assert!(model.public_view().get("max_output_tokens").is_none());
        assert!(
            serde_json::to_value(&model)
                .unwrap()
                .get("max_output_tokens")
                .is_none()
        );
        let model = model.build().unwrap().model;
        assert_eq!(model.max_output_tokens, None);
        assert_eq!(model.context_window, Some(256_000));
    }

    #[test]
    fn configuration_accepts_the_maximum_window_and_long_credentials() {
        let key = "a".repeat(4097);
        let input = format!("4\n\n\nmodel\n{key}\n\n1500001\n1500000\n\n");
        let mut output = Vec::new();
        let model = read_model(&mut input.as_bytes(), &mut output, false)
            .unwrap()
            .unwrap();
        assert!(
            String::from_utf8(output)
                .unwrap()
                .contains("请输入 1 到 1500000")
        );
        assert!(model.has_api_key());
        assert_eq!(model.build().unwrap().model.context_window, Some(1_500_000));
    }

    #[test]
    fn messages_requires_a_value_and_keeps_the_entered_limit() {
        let mut input = "2\n\n\nclaude-fixture\n\n\n32768\n\n\n".as_bytes();
        let mut output = Vec::new();
        let model = read_model(&mut input, &mut output, false).unwrap().unwrap();
        assert!(String::from_utf8(output).unwrap().contains("此项必填"));
        assert_eq!(model.build().unwrap().model.max_output_tokens, Some(32_768));
    }
}
