use clap::Parser;
use epub_builder::EpubBuilder;
use epub_builder::EpubContent;
use epub_builder::ZipLibrary;
use regex::Regex;
use serde::Deserialize;
use std::fs;
use std::fs::File;
use std::path::{Path, PathBuf};
use anyhow::{anyhow, Result};

#[derive(Parser)]
#[command(name = "txt2epub")]
#[command(about = "将txt文件转换为epub格式")]
#[command(version)]
struct Args {
    /// 输入的txt文件路径
    #[arg(help = "输入的txt文件路径")]
    txt_file: PathBuf,

    /// 章节分割正则表达式（单个，会覆盖配置文件中的所有模式）
    #[arg(
        short = 'p',
        long = "pattern",
        help = "章节分割正则表达式（会覆盖配置文件设置）"
    )]
    pattern: Option<String>,

    /// 配置文件路径
    #[arg(
        short = 'c',
        long = "config",
        default_value = "config.toml",
        help = "配置文件路径"
    )]
    config: PathBuf,

    /// 输出的epub文件路径
    #[arg(
        short = 'o',
        long = "output",
        help = "输出的epub文件路径 (默认: 与输入文件同目录同名)"
    )]
    output: Option<PathBuf>,

    /// 书籍标签 (逗号分隔)
    #[arg(
        short = 't',
        long = "tags",
        help = "书籍标签 (逗号分隔)",
        value_delimiter = ','
    )]
    tags: Option<Vec<String>>,
}

#[derive(Debug, Deserialize)]
struct Config {
    chapters: ChapterConfig,
    epub: EpubConfig,
}

#[derive(Debug, Deserialize)]
struct ChapterConfig {
    patterns: Vec<String>,
}

#[derive(Debug, Deserialize)]
struct EpubConfig {
    default_author: String,
    default_description: String,
    default_language: String,
    #[serde(default)]
    default_subjects: Vec<String>,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            chapters: ChapterConfig {
                patterns: vec![
                    "第[一二三四五六七八九十百千万\\d]+章[^\\n]*".to_string(),
                    "Chapter\\s+\\d+[^\\n]*".to_string(),
                    "^\\d+\\.[^\\n]*".to_string(),
                ],
            },
            epub: EpubConfig {
                default_author: "Txt2Epub".to_string(),
                default_description: "由txt2epub工具生成".to_string(),
                default_language: "zh".to_string(),
                default_subjects: vec![],
            },
        }
    }
}

struct Chapter {
    title: String,
    content: String,
}

struct Txt2EpubConverter {
    txt_file: PathBuf,
    compiled_patterns: Vec<Regex>,
    combined_pattern: Option<Regex>,
    book_title: String,
    config: Config,
}

impl Txt2EpubConverter {
    fn new(txt_file: PathBuf, patterns: Vec<String>, config: Config) -> Result<Self> {
        if !txt_file.exists() {
            return Err(anyhow!("文件不存在: {}", txt_file.display()));
        }

        let book_title = txt_file
            .file_stem()
            .and_then(|s| s.to_str())
            .ok_or_else(|| anyhow!("无法获取文件名"))?
            .to_string();

        // 预编译所有正则表达式模式
        let compiled_patterns: Result<Vec<Regex>> = patterns
            .iter()
            .map(|pattern| {
                Regex::new(pattern)
                    .map_err(|e| anyhow!("正则表达式错误 {}: {}", pattern, e))
            })
            .collect();
        let compiled_patterns = compiled_patterns?;

        // 创建组合模式以进行快速预筛选
        let combined_pattern = if patterns.len() > 1 {
            let combined = patterns.join("|");
            Regex::new(&format!("^({})$", combined))
                .map_err(|e| anyhow!("组合正则表达式错误: {}", e))?
                .into()
        } else {
            None
        };

        Ok(Self {
            txt_file,
            compiled_patterns,
            combined_pattern,
            book_title,
            config,
        })
    }

    fn load_config(config_path: &Path) -> Result<Config> {
        if config_path.exists() {
            let content = fs::read_to_string(config_path)
                .map_err(|e| anyhow!("读取配置文件失败 {}: {}", config_path.display(), e))?;

            let config: Config = toml::from_str(&content)
                .map_err(|e| anyhow!("解析配置文件失败: {}", e))?;

            Ok(config)
        } else {
            println!("警告: 配置文件不存在 {}, 使用默认配置", config_path.display());
            Ok(Config::default())
        }
    }

    fn read_txt_file(&self) -> Result<String> {
        // 尝试不同编码读取文件
        let content = fs::read_to_string(&self.txt_file);

        match content {
            Ok(content) => Ok(content),
            Err(_) => {
                // 如果UTF-8失败，尝试其他编码（这里简化处理，实际可能需要其他encoding库）
                Err(anyhow!("无法读取文件，请确保文件编码为UTF-8"))
            }
        }
    }

    fn split_chapters(&self, content: &str) -> Result<Vec<Chapter>> {
        println!("使用 {} 个章节模式进行匹配...", self.compiled_patterns.len());

        // 按行处理，确保每行只匹配一次，如果匹配则整行都是标题
        let lines: Vec<&str> = content.lines().collect();
        let mut chapters = Vec::new();
        let mut first_chapter = true;

        // 使用字符位置而不是字节位置来跟踪
        let mut char_indices: Vec<usize> = Vec::new();
        let mut current_char_pos = 0;

        // 计算每行在字符串中的字符位置
        for line in &lines {
            char_indices.push(current_char_pos);
            current_char_pos += line.chars().count() + 1; // +1 for newline character
        }

        let mut current_content_start_line = 0; // 当前章节内容开始的行号
        let mut current_title = String::new(); // 当前章节标题

        for (line_index, line) in lines.iter().enumerate() {
            let trimmed_line = line.trim();

            // 空行跳过
            if trimmed_line.is_empty() {
                continue;
            }

            let mut matched_pattern = None;

            // 使用组合模式进行快速预筛选（如果有多个模式）
            if let Some(ref combined_regex) = self.combined_pattern {
                if combined_regex.is_match(trimmed_line) {
                    // 如果组合模式匹配，再逐个检查具体模式以确定优先级
                    for (pattern_index, regex) in self.compiled_patterns.iter().enumerate() {
                        if regex.is_match(trimmed_line) {
                            matched_pattern = Some(pattern_index);
                            break;
                        }
                    }
                }
            } else {
                // 如果只有一个模式，直接匹配
                if let Some(regex) = self.compiled_patterns.first()
                    && regex.is_match(trimmed_line) {
                        matched_pattern = Some(0);
                    }
            }

            // 如果找到匹配，处理当前章节并开始新章节
            if let Some(pattern_index) = matched_pattern {
                let title = trimmed_line.trim().to_string();

                println!("匹配到标题: \"{}\" (模式索引: {}, 行号: {})", title, pattern_index, line_index + 1);

                if !first_chapter {
                    // 保存前一个章节的内容
                    let chapter_content = self.extract_content_between_lines(
                        content,
                        current_content_start_line,
                        line_index
                    )?;

                    if !chapter_content.is_empty() {
                        chapters.push(Chapter {
                            title: current_title.clone(),
                            content: chapter_content,
                        });
                    }
                } else {
                    first_chapter = false;
                }

                // 更新新章节的信息
                current_title = title;
                current_content_start_line = line_index + 1; // 下一行开始是新章节内容
            }
        }

        // 处理最后一个章节
        if !first_chapter && current_content_start_line < lines.len() {
            let chapter_content = self.extract_content_from_line(
                content,
                current_content_start_line
            )?;

            if !chapter_content.is_empty() {
                chapters.push(Chapter {
                    title: current_title,
                    content: chapter_content,
                });
            }
        }

        if chapters.is_empty() {
            println!("未找到匹配的章节标题，整个文件作为一章");
            // 如果没有找到章节，整个文件作为一章
            return Ok(vec![Chapter {
                title: self.book_title.clone(),
                content: content.trim().to_string(),
            }]);
        }

        println!("找到 {} 个有效章节", chapters.len());

        Ok(chapters)
    }

    // 辅助函数：从指定行开始提取内容到文件末尾
    fn extract_content_from_line(&self, content: &str, start_line: usize) -> Result<String> {
        let lines: Vec<&str> = content.lines().collect();
        if start_line >= lines.len() {
            return Ok(String::new());
        }

        let content_lines: Vec<String> = lines[start_line..].iter()
            .copied()
            .skip_while(|line| {
                // 跳过可能的空行
                line.trim().is_empty()
            })
            .take_while(|line| {
                // 确保不是章节标题行
                let trimmed = line.trim();

                // 检查是否匹配任何章节模式
                !self.compiled_patterns.iter().any(|regex| regex.is_match(trimmed))
            })
            .map(|line| line.to_string())
            .collect();

        Ok(content_lines.join("\n").trim().to_string())
    }

    // 辅助函数：提取两个行号之间的内容
    fn extract_content_between_lines(&self, content: &str, start_line: usize, end_line: usize) -> Result<String> {
        let lines: Vec<&str> = content.lines().collect();
        if start_line >= end_line || start_line >= lines.len() {
            return Ok(String::new());
        }

        let content_lines: Vec<String> = lines[start_line..end_line].iter()
            .copied()
            .skip_while(|line| {
                // 跳过可能的空行
                line.trim().is_empty()
            })
            .map(|line| line.to_string())
            .collect();

        Ok(content_lines.join("\n").trim().to_string())
    }

    fn text_to_html(&self, chapter: &Chapter) -> Result<String> {
        let lines: Vec<&str> = chapter.content.lines().collect();

        // 直接使用章节标题，不需要重新提取
        let chapter_title = chapter.title.clone();
        let mut content_lines = Vec::new();
        let mut skip_title_line = false;

        // 查找并跳过标题行，避免重复显示
        for line in lines {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }

            // 如果这一行就是章节标题，跳过它
            if trimmed == chapter_title && !skip_title_line {
                skip_title_line = true;
                continue;
            }

            content_lines.push(trimmed);
        }

        // 构建HTML
        let mut html = String::new();
        html.push_str("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n");
        html.push_str("<html xmlns=\"http://www.w3.org/1999/xhtml\">\n");
        html.push_str("<head>\n");
        html.push_str(&format!("<title>{}</title>\n", html_escape(&chapter.title)));
        html.push_str("<meta charset=\"UTF-8\"/>\n");
        html.push_str("<link rel=\"stylesheet\" type=\"text/css\" href=\"styles.css\"/>\n");
        html.push_str("</head>\n");
        html.push_str("<body>\n");

        if !chapter_title.is_empty() {
            html.push_str(&format!("<h1 class=\"chapter-title\">{}</h1>\n",
                html_escape(&chapter_title)));
        }

        for line in content_lines {
            html.push_str(&format!("<p>{}</p>\n", html_escape(line)));
        }

        html.push_str("</body>\n");
        html.push_str("</html>");

        Ok(html)
    }

    fn generate_css(&self) -> String {
        r#"
@namespace epub "http://www.idpf.org/2007/ops";

body {
    font-family: "Noto Serif CJK SC", "Source Han Serif CN", "思源宋体", serif;
    line-height: 1.8;
    margin: 2em;
    font-size: 16px;
}

h1 {
    color: #333;
    font-size: 1.5em;
    border-bottom: 2px solid #333;
    padding-bottom: 0.5em;
    margin-bottom: 1em;
    text-align: center;
}

h1.chapter-title {
    font-size: 1.8em;
    text-align: center;
    margin: 2em 0;
    font-weight: bold;
}

p {
    text-indent: 2em;
    margin-bottom: 1em;
    text-align: justify;
}
"#.to_string()
    }

    fn create_epub(&self, chapters: Vec<Chapter>, output_path: &Path) -> Result<()> {
        // 创建EPUB构建器
        let zip_lib = ZipLibrary::new()
            .map_err(|e| anyhow!("创建Zip库失败: {}", e))?;
        let mut builder = EpubBuilder::new(zip_lib)
            .map_err(|e| anyhow!("创建EPUB构建器失败: {}", e))?;

        // 设置元数据
        builder.set_title(&self.book_title);
        builder.set_authors(vec![self.config.epub.default_author.clone()]);
        builder.set_description(vec![self.config.epub.default_description.clone()]);
        builder.set_lang(&self.config.epub.default_language);

        // 添加标签 (Subjects)
        for subject in &self.config.epub.default_subjects {
            builder.add_subject(subject);
        }

        // 添加CSS样式
        builder.add_resource(
            "styles.css",
            self.generate_css().as_bytes(),
            "text/css",
        ).map_err(|e| anyhow!("添加CSS失败: {}", e))?;

        // 添加章节
        let mut current_page = 1;
        for chapter in chapters {
            let html_content = self.text_to_html(&chapter)?;
            let file_name = format!("chapter_{:03}.xhtml", current_page);

            builder.add_content(
                EpubContent::new(&file_name, html_content.as_bytes())
                    .title(&chapter.title)
                    .level(1),
            ).map_err(|e| anyhow!("添加章节失败: {}", e))?;

            current_page += 1;
        }

        // 生成EPUB文件
        let mut file = File::create(output_path)
            .map_err(|e| anyhow!("创建输出文件失败: {}", e))?;

        builder.generate(&mut file)
            .map_err(|e| anyhow!("生成EPUB文件失败: {}", e))?;

        Ok(())
    }

    fn convert(&self, output_path: Option<PathBuf>) -> Result<PathBuf> {
        println!("正在读取文件: {}", self.txt_file.display());
        let content = self.read_txt_file()?;

        println!("正在分割章节...");
        let chapters = self.split_chapters(&content)?;
        println!("找到 {} 个章节", chapters.len());

        let output_path = match output_path {
            Some(path) => {
                if path.extension().is_none() {
                    path.with_extension("epub")
                } else {
                    path
                }
            }
            None => self.txt_file.with_extension("epub"),
        };

        println!("正在创建EPUB...");
        self.create_epub(chapters, &output_path)?;

        println!("转换完成: {}", output_path.display());
        Ok(output_path)
    }
}

fn html_escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#x27;")
}

fn main() -> Result<()> {
    let args = Args::parse();

    // 加载配置文件
    let mut config = Txt2EpubConverter::load_config(&args.config)?;

    // 如果命令行指定了标签，覆盖配置文件中的标签
    if let Some(tags) = args.tags {
        println!("使用命令行指定的 {} 个标签", tags.len());
        config.epub.default_subjects = tags;
    }

    // 确定使用的正则表达式
    let patterns = if let Some(pattern) = args.pattern {
        println!("使用命令行指定的单个正则表达式: {}", pattern);
        vec![pattern]
    } else {
        println!("使用配置文件中的 {} 个正则表达式", config.chapters.patterns.len());
        config.chapters.patterns.clone()
    };

    let converter = Txt2EpubConverter::new(args.txt_file.clone(), patterns, config)?;
    converter.convert(args.output)?;

    Ok(())
}
