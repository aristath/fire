pub const GATEWAY_ADDR: &str = "gateway_addr";
pub const WEB_ADDR: &str = "web_addr";
pub const WORK_DIR: &str = "work_dir";
pub const PIPELINES_DIR: &str = "pipelines_dir";
pub const PYTHON_BIN: &str = "python_bin";
pub const AGENT_BIN: &str = "agent_bin";

pub const DEFAULT_GATEWAY_ADDR: &str = "127.0.0.1:4001";
pub const DEFAULT_WEB_ADDR: &str = "127.0.0.1:8090";
pub const DEFAULT_PYTHON_BIN: &str = "python3";
pub const DEFAULT_AGENT_BIN: &str = "pi";

pub const IBKR_USERID: &str = "ibkr_userid";
pub const IBKR_PASSWORD: &str = "ibkr_password";
pub const TOTP_SECRET: &str = "totp_secret";
pub const EODHD_API_TOKEN: &str = "eodhd_api_token";
pub const FLEX_TOKEN: &str = "flex_token";
pub const FLEX_QUERY_ID: &str = "flex_query_id";

pub const TWS_SERVER: &str = "tws_server";
pub const TWS_SERVER_PAPER: &str = "tws_server_paper";
pub const READ_ONLY_API: &str = "read_only_api";
pub const TWS_MASTER_CLIENT_ID: &str = "tws_master_client_id";
pub const CONTROLLER_DEBUG: &str = "controller_debug";
pub const GATEWAY_TRADING_MODE: &str = "gateway_trading_mode";

pub const DEFAULT_TWS_SERVER: &str = "cdc1.ibllc.com";
pub const DEFAULT_TWS_SERVER_PAPER: &str = "cdc1.ibllc.com";
pub const DEFAULT_READ_ONLY_API: &str = "no";
pub const DEFAULT_TWS_MASTER_CLIENT_ID: &str = "100";
pub const DEFAULT_CONTROLLER_DEBUG: &str = "0";
pub const DEFAULT_GATEWAY_TRADING_MODE: &str = "paper";

pub const ALL_KEYS: &[&str] = &[
    GATEWAY_ADDR,
    WEB_ADDR,
    WORK_DIR,
    PIPELINES_DIR,
    PYTHON_BIN,
    AGENT_BIN,
    IBKR_USERID,
    IBKR_PASSWORD,
    TOTP_SECRET,
    EODHD_API_TOKEN,
    FLEX_TOKEN,
    FLEX_QUERY_ID,
    TWS_SERVER,
    TWS_SERVER_PAPER,
    READ_ONLY_API,
    TWS_MASTER_CLIENT_ID,
    CONTROLLER_DEBUG,
    GATEWAY_TRADING_MODE,
];

pub const GATEWAY_KEYS: &[&str] = &[
    IBKR_USERID,
    IBKR_PASSWORD,
    TOTP_SECRET,
    TWS_SERVER,
    TWS_SERVER_PAPER,
    READ_ONLY_API,
    TWS_MASTER_CLIENT_ID,
    CONTROLLER_DEBUG,
    GATEWAY_TRADING_MODE,
];
