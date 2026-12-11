//! Encoders and decoders of record batches: Arrow IPC streams, Parquet and
//! CSV.

use std::io::{Read, Write};
use std::path::Path;
use std::sync::Arc;

use anyhow::{Context, Result, bail};
use arrow_array::builder::StringBuilder;
use arrow_array::cast::AsArray;
use arrow_array::{ArrayRef, RecordBatch, StringArray};
use arrow_ipc::reader::StreamReader;
use arrow_ipc::writer::StreamWriter;
use arrow_schema::{DataType, Field, Schema, SchemaRef};
use parquet::arrow::ArrowWriter;
use parquet::file::metadata::KeyValue;
use parquet::file::properties::WriterProperties;

use crate::is_geometry_field;

/// Writes an Arrow IPC stream piece by piece: the schema message first, then
/// one message per record batch, then the end marker.
pub struct IpcStreamEncoder {
    writer: StreamWriter<Vec<u8>>,
}

impl IpcStreamEncoder {
    pub fn new(schema: &Schema) -> Result<Self> {
        Ok(Self {
            writer: StreamWriter::try_new(Vec::new(), schema)?,
        })
    }

    /// The bytes written since the last call.
    fn take(&mut self) -> Vec<u8> {
        std::mem::take(self.writer.get_mut())
    }

    /// The schema message. Call once, before the first batch.
    pub fn start(&mut self) -> Vec<u8> {
        self.take()
    }

    /// The bytes of one record batch (with its dictionaries when new).
    pub fn batch(&mut self, batch: &RecordBatch) -> Result<Vec<u8>> {
        self.writer.write(batch)?;
        Ok(self.take())
    }

    /// The end-of-stream marker.
    pub fn finish(mut self) -> Result<Vec<u8>> {
        self.writer.finish()?;
        Ok(self.take())
    }
}

/// A whole Arrow IPC stream in memory.
pub fn encode_ipc_stream(schema: &Schema, batches: &[RecordBatch]) -> Result<Vec<u8>> {
    let mut writer = StreamWriter::try_new(Vec::new(), schema)?;
    for batch in batches {
        writer.write(batch)?;
    }
    writer.finish()?;
    Ok(writer.into_inner()?)
}

/// Reads an Arrow IPC stream to its end.
pub fn decode_ipc_stream(reader: impl Read) -> Result<(SchemaRef, Vec<RecordBatch>)> {
    let reader = StreamReader::try_new(reader, None).context("reading Arrow IPC stream")?;
    let schema = reader.schema();
    let batches = reader
        .collect::<Result<Vec<_>, _>>()
        .context("reading Arrow IPC record batch")?;
    Ok((schema, batches))
}

/// Joins Arrow IPC streams with one schema into one stream. A first column
/// `column` holds the name that each stream came with. `metadata` goes into
/// the schema.
pub fn join_ipc_streams(
    column: &str,
    streams: &[(&str, &[u8])],
    metadata: &[(&str, String)],
) -> Result<Vec<u8>> {
    let mut writer = None::<(SchemaRef, SchemaRef, StreamWriter<Vec<u8>>)>;
    for (name, bytes) in streams {
        let (schema, batches) = decode_ipc_stream(*bytes)?;
        if writer.is_none() {
            let mut fields = vec![Arc::new(Field::new(column, DataType::Utf8, false))];
            fields.extend(schema.fields().iter().cloned());
            let mut notes = schema.metadata().clone();
            notes.extend(metadata.iter().map(|(k, v)| (k.to_string(), v.clone())));
            let joined = Arc::new(Schema::new_with_metadata(fields, notes));
            let stream = StreamWriter::try_new(Vec::new(), &joined)?;
            writer = Some((Arc::clone(&schema), joined, stream));
        }
        let (first, joined, writer) = writer.as_mut().expect("the writer was made above");
        if first.fields() != schema.fields() {
            bail!(
                "the tables of '{name}' and '{}' have other columns",
                streams[0].0
            );
        }
        for batch in batches {
            let names = StringArray::from_iter_values(std::iter::repeat_n(name, batch.num_rows()));
            let mut columns = vec![Arc::new(names) as ArrayRef];
            columns.extend(batch.columns().iter().cloned());
            writer.write(&RecordBatch::try_new(Arc::clone(joined), columns)?)?;
        }
    }
    let Some((.., mut writer)) = writer else {
        bail!("there is no table to join");
    };
    writer.finish()?;
    Ok(writer.into_inner()?)
}

/// One step of reading an Arrow IPC stream.
pub enum IpcEvent<'a> {
    /// The schema, before any batch.
    Schema(&'a SchemaRef),
    Batch(RecordBatch),
}

/// Reads an Arrow IPC stream step by step. `on_event` returns `false` to
/// stop reading early.
pub fn read_ipc_stream(
    reader: impl Read,
    mut on_event: impl FnMut(IpcEvent<'_>) -> Result<bool>,
) -> Result<()> {
    let reader = StreamReader::try_new(reader, None).context("reading Arrow IPC stream")?;
    if !on_event(IpcEvent::Schema(&reader.schema()))? {
        return Ok(());
    }
    for batch in reader {
        if !on_event(IpcEvent::Batch(
            batch.context("reading Arrow IPC record batch")?,
        ))? {
            break;
        }
    }
    Ok(())
}

/// Parquet bytes of the batches. A table with a WKB geometry column gets
/// GeoParquet 1.1 `geo` metadata, so GeoPandas, DuckDB spatial, GDAL and
/// QGIS read it as a spatial layer.
pub fn write_parquet(
    writer: impl Write + Send,
    schema: &SchemaRef,
    batches: &[RecordBatch],
) -> Result<()> {
    let geometry_columns = schema
        .fields()
        .iter()
        .filter(|field| is_geometry_field(field))
        .map(|field| field.name().clone())
        .collect::<Vec<_>>();
    let mut properties = WriterProperties::builder();
    if let Some(primary) = geometry_columns.first() {
        let columns = geometry_columns
            .iter()
            .map(|name| {
                (
                    name.clone(),
                    serde_json::json!({"encoding": "WKB", "geometry_types": []}),
                )
            })
            .collect::<serde_json::Map<_, _>>();
        let geo = serde_json::json!({
            "version": "1.1.0",
            "primary_column": primary,
            "columns": columns,
        });
        properties = properties.set_key_value_metadata(Some(vec![KeyValue::new(
            "geo".to_string(),
            geo.to_string(),
        )]));
    }
    let mut writer = ArrowWriter::try_new(writer, Arc::clone(schema), Some(properties.build()))?;
    for batch in batches {
        writer.write(batch)?;
    }
    writer.close()?;
    Ok(())
}

/// CSV text of the batches, with a header row. Dictionary columns are
/// written as their labels and WKB geometry columns as hexadecimal WKB.
pub fn write_csv(writer: impl Write, batches: &[RecordBatch]) -> Result<()> {
    let mut writer = arrow_csv::WriterBuilder::new()
        .with_header(true)
        .build(writer);
    for batch in batches {
        writer.write(&csv_batch(batch)?)?;
    }
    Ok(())
}

fn csv_batch(batch: &RecordBatch) -> Result<RecordBatch> {
    let schema = batch.schema();
    let mut fields = Vec::with_capacity(schema.fields().len());
    let mut columns: Vec<ArrayRef> = Vec::with_capacity(schema.fields().len());
    for (field, column) in schema.fields().iter().zip(batch.columns()) {
        match field.data_type() {
            DataType::Binary => {
                let binary = column.as_binary::<i32>();
                let mut builder = StringBuilder::new();
                for value in binary.iter() {
                    builder.append_option(value.map(hex::encode));
                }
                fields.push(Field::new(field.name(), DataType::Utf8, true));
                columns.push(Arc::new(builder.finish()));
            }
            DataType::Dictionary(_, _) => {
                let dictionary = column
                    .as_any_dictionary_opt()
                    .context("dictionary column has another layout")?;
                let labels = dictionary
                    .values()
                    .as_string_opt::<i32>()
                    .context("dictionary column must hold strings")?;
                let mut builder = StringBuilder::new();
                for key in dictionary.normalized_keys() {
                    builder.append_value(labels.value(key));
                }
                fields.push(Field::new(field.name(), DataType::Utf8, false));
                columns.push(Arc::new(builder.finish()));
            }
            DataType::FixedSizeList(_, _) => bail!(
                "column {} holds one list per row; use the long matrix layout for CSV",
                field.name()
            ),
            _ => {
                fields.push(field.as_ref().clone());
                columns.push(Arc::clone(column));
            }
        }
    }
    Ok(RecordBatch::try_new(
        Arc::new(Schema::new(fields)),
        columns,
    )?)
}

/// Writes the batches to `path` as `.parquet`, `.csv`, or an Arrow IPC
/// stream (`.arrows`, `.arrow`), chosen by the file extension.
pub fn write_table_file(path: &Path, schema: &SchemaRef, batches: &[RecordBatch]) -> Result<()> {
    let extension = path
        .extension()
        .and_then(|extension| extension.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    let file = || {
        std::fs::File::create(path)
            .map(std::io::BufWriter::new)
            .with_context(|| format!("creating {}", path.display()))
    };
    match extension.as_str() {
        "parquet" | "geoparquet" => write_parquet(file()?, schema, batches),
        "csv" => write_csv(file()?, batches),
        "arrow" | "arrows" | "ipc" => {
            let mut writer = StreamWriter::try_new(file()?, schema)?;
            for batch in batches {
                writer.write(batch)?;
            }
            writer.finish()?;
            Ok(())
        }
        other => bail!("unsupported table file extension {other:?}; use .parquet, .csv or .arrows"),
    }
}
