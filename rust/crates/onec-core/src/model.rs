//! Domain model for parsed 1C metadata (1:1 parity with `onec_vecgraph.parsing.model`).

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Plural dump folder -> metadata object kind (identical across Configurator XML and EDT).
pub const TYPE_FOLDERS: &[(&str, &str)] = &[
    ("Catalogs", "Catalog"),
    ("Documents", "Document"),
    ("DocumentJournals", "DocumentJournal"),
    ("Enums", "Enum"),
    ("Reports", "Report"),
    ("DataProcessors", "DataProcessor"),
    ("InformationRegisters", "InformationRegister"),
    ("AccumulationRegisters", "AccumulationRegister"),
    ("AccountingRegisters", "AccountingRegister"),
    ("CalculationRegisters", "CalculationRegister"),
    ("ChartsOfCharacteristicTypes", "ChartOfCharacteristicTypes"),
    ("ChartsOfAccounts", "ChartOfAccounts"),
    ("ChartsOfCalculationTypes", "ChartOfCalculationTypes"),
    ("BusinessProcesses", "BusinessProcess"),
    ("Tasks", "Task"),
    ("CommonModules", "CommonModule"),
    ("Roles", "Role"),
    ("Constants", "Constant"),
    ("ExchangePlans", "ExchangePlan"),
    ("EventSubscriptions", "EventSubscription"),
    ("ScheduledJobs", "ScheduledJob"),
    ("SessionParameters", "SessionParameter"),
    ("CommonPictures", "CommonPicture"),
    ("CommonTemplates", "CommonTemplate"),
    ("CommonForms", "CommonForm"),
    ("CommonCommands", "CommonCommand"),
    ("CommonAttributes", "CommonAttribute"),
    ("DefinedTypes", "DefinedType"),
    ("FunctionalOptions", "FunctionalOption"),
    ("FunctionalOptionsParameters", "FunctionalOptionsParameter"),
    ("Languages", "Language"),
    ("WebServices", "WebService"),
    ("HTTPServices", "HTTPService"),
    ("WSReferences", "WSReference"),
    ("FilterCriteria", "FilterCriterion"),
    ("SettingsStorages", "SettingsStorage"),
    ("CommandGroups", "CommandGroup"),
    ("DocumentNumerators", "DocumentNumerator"),
    ("StyleItems", "StyleItem"),
    ("Interfaces", "Interface"),
    ("XDTOPackages", "XDTOPackage"),
    ("ExternalDataSources", "ExternalDataSource"),
    ("IntegrationServices", "IntegrationService"),
    ("Subsystems", "Subsystem"),
];

pub const CODE_FOLDERS: &[(&str, &str)] = &[
    ("Catalogs", "Catalog"),
    ("Documents", "Document"),
    ("DocumentJournals", "DocumentJournal"),
    ("Enums", "Enum"),
    ("Reports", "Report"),
    ("DataProcessors", "DataProcessor"),
    ("InformationRegisters", "InformationRegister"),
    ("AccumulationRegisters", "AccumulationRegister"),
    ("AccountingRegisters", "AccountingRegister"),
    ("CalculationRegisters", "CalculationRegister"),
    ("ChartsOfCharacteristicTypes", "ChartOfCharacteristicTypes"),
    ("ChartsOfAccounts", "ChartOfAccounts"),
    ("ChartsOfCalculationTypes", "ChartOfCalculationTypes"),
    ("BusinessProcesses", "BusinessProcess"),
    ("Tasks", "Task"),
    ("CommonModules", "CommonModule"),
    ("Roles", "Role"),
    ("Constants", "Constant"),
    ("ExchangePlans", "ExchangePlan"),
    ("EventSubscriptions", "EventSubscription"),
    ("ScheduledJobs", "ScheduledJob"),
    ("SessionParameters", "SessionParameter"),
    ("CommonPictures", "CommonPicture"),
    ("CommonTemplates", "CommonTemplate"),
    ("CommonForms", "CommonForm"),
    ("CommonCommands", "CommonCommand"),
    ("CommonAttributes", "CommonAttribute"),
    ("DefinedTypes", "DefinedType"),
    ("FunctionalOptions", "FunctionalOption"),
    ("FunctionalOptionsParameters", "FunctionalOptionsParameter"),
    ("Languages", "Language"),
    ("WebServices", "WebService"),
    ("HTTPServices", "HTTPService"),
    ("WSReferences", "WSReference"),
    ("FilterCriteria", "FilterCriterion"),
    ("SettingsStorages", "SettingsStorage"),
    ("CommandGroups", "CommandGroup"),
    ("DocumentNumerators", "DocumentNumerator"),
    ("StyleItems", "StyleItem"),
    ("Interfaces", "Interface"),
    ("XDTOPackages", "XDTOPackage"),
    ("ExternalDataSources", "ExternalDataSource"),
    ("IntegrationServices", "IntegrationService"),
    ("Subsystems", "Subsystem"),
    ("Configuration", "Configuration"),
];

pub fn kind_for_type_folder(folder: &str) -> Option<&'static str> {
    TYPE_FOLDERS
        .iter()
        .find(|(f, _)| *f == folder)
        .map(|(_, k)| *k)
}

pub fn kind_for_code_folder(folder: &str) -> Option<&'static str> {
    CODE_FOLDERS
        .iter()
        .find(|(f, _)| *f == folder)
        .map(|(_, k)| *k)
}

pub fn template_type_for(suffix: &str) -> &'static str {
    match suffix.to_ascii_lowercase().as_str() {
        ".mxlx" | ".mxl" | ".xml" => "SpreadsheetDocument",
        ".dcs" => "DataCompositionSchema",
        ".txt" => "TextDocument",
        ".html" | ".htmldoc" => "HTMLDocument",
        ".bin" => "BinaryData",
        ".png" | ".jpg" => "Picture",
        ".addin" => "AddIn",
        ".grs" => "GraphicalSchema",
        ".geo" => "GeographicalSchema",
        ".mob" => "MobileAppTemplate",
        _ => "Unknown",
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TypeRef {
    pub raw: String,
    pub category: String, // "primitive" | "reference" | "typeset"
    pub ref_kind: Option<String>,
    pub ref_name: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Field {
    pub name: String,
    pub role: String, // "Attribute" | "Dimension" | "Resource"
    pub fqn: String,
    pub synonym: String,
    pub comment: String,
    pub uuid: Option<String>,
    pub types: Vec<TypeRef>,
    pub type_text: String,
    pub fill_checking: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TabularSection {
    pub name: String,
    pub fqn: String,
    pub synonym: String,
    pub comment: String,
    pub uuid: Option<String>,
    pub fill_checking: String,
    pub fields: Vec<Field>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EnumValue {
    pub name: String,
    pub fqn: String,
    pub synonym: String,
    pub comment: String,
    pub uuid: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Predefined {
    pub name: String,
    pub fqn: String,
    pub code: String,
    pub description: String,
    pub is_folder: bool,
    pub uuid: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FormRef {
    pub name: String,
    pub fqn: String,
    pub module_path: Option<String>,
    pub form_path: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModuleRef {
    pub module_type: String,
    pub fqn: String,
    pub path: String,
    pub size: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TemplateRef {
    pub name: String,
    pub fqn: String,
    pub template_type: String,
    pub path: String,
    pub size: u64,
    pub synonym: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommandRef {
    pub name: String,
    pub fqn: String,
    pub module_path: Option<String>,
    pub synonym: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RlsEntry {
    pub condition: Option<String>,
    pub fields: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoleRight {
    pub object_fqn: String,
    pub rights: BTreeMap<String, bool>,
    pub restrictions: BTreeMap<String, Vec<RlsEntry>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct RightsMeta {
    pub set_for_new_objects: bool,
    pub set_for_attributes_by_default: bool,
    pub independent_rights_of_child_objects: bool,
    pub restriction_templates: Vec<(String, String)>, // (name, condition)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FormHandler {
    pub event: Option<String>,
    pub handler: String,
    pub element: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct MetaObject {
    pub kind: String,
    pub name: String,
    pub fqn: String,
    pub config_id: String,
    pub synonym: String,
    pub comment: String,
    pub uuid: Option<String>,
    pub belonging: String,
    pub config_version: Option<String>,
    pub flags: BTreeMap<String, String>,
    pub details: BTreeMap<String, String>,
    pub fields: Vec<Field>,
    pub tabular: Vec<TabularSection>,
    pub enum_values: Vec<EnumValue>,
    pub predefined: Vec<Predefined>,
    pub forms: Vec<FormRef>,
    pub modules: Vec<ModuleRef>,
    pub templates: Vec<TemplateRef>,
    pub commands: Vec<CommandRef>,
    pub owners: Vec<String>,
    pub register_records: Vec<String>,
    pub content: Vec<String>,
    pub child_subsystems: Vec<String>,
    pub source_types: Vec<TypeRef>,
    pub event: Option<String>,
    pub handler_module_fqn: Option<String>,
    pub handler_method: Option<String>,
    pub handler_raw: Option<String>,
    pub rights: Vec<RoleRight>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConfigPart {
    pub config_id: String,
    pub name: String,
    pub root_dir: String,
    pub is_extension: bool,
    pub purpose: Option<String>,
    pub name_prefix: String,
    pub uuid: Option<String>,
    pub synonym: String,
    pub fmt: String, // "configurator" | "edt"
}

/// Slim metadata card extracted solely for FTS5 indexing (zero extra dir/stat scans).
#[derive(Debug, Clone, Default)]
pub struct SlimObjectCard {
    pub kind: String,
    pub name: String,
    pub synonym: String,
    pub fields: Vec<(String, String)>,               // (name, synonym)
    pub tabular: Vec<(String, String, Vec<String>)>, // (name, synonym, field_names)
    pub enum_values: Vec<(String, String)>,          // (name, synonym)
}
